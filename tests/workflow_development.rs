//! Exercise the code delivery fixture through the library, reopening the runtime each tick.
//! Only the Pi transport is simulated. Git, checks and review settlement are real.
mod support;

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use orbita::{Runtime, engine::review_matches, store::Store, workflow::actions};
use serde_json::{Value, json};

const DEVELOPMENT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/workflows/development.yaml"
);

fn install_fixture(home: &Path) -> Result<()> {
    // Keep pi.sh's normal file edits, authenticated operations and source reads.
    // Record the same reply in JSONL before it settles, so sample sees this turn.
    let script = include_str!("fixtures/pi.sh")
        .replace(
            "*'Loop action: brainstorm_'*|*'Loop action: research_'*)",
            r#"*'Loop action: research_analyze'*) output=5; result='{"status":"research"}' ;;
                *'Loop action: brainstorm_'*|*'Loop action: research_'*)"#,
        )
        .replace(
            r#"echo '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}'"#,
            r#"case "$request" in
                *'/orbita-protocol '*)
                    node -e 'const id = JSON.parse(process.argv[1]).message.split(" ")[1].split("\n")[0];
                    console.log(JSON.stringify({type:"response", id:"prompt",success:true,data:{disposition:"handled"}}));
                    console.log(JSON.stringify({type:"message_end",message:{role:"custom",customType:"pi-loop.event",details:{id}}}));' "$request" ;;
                *) echo '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}' ;;
            esac"#,
        )
        .replace(
            r#"echo '{"type":"agent_start"}'"#,
            r#"echo '{"type":"agent_start"}'
            case "$result" in
                *'"status":"delegate"'*)
                    node "$HOME/delegate.cjs" "$result"
                    echo '{"type":"agent_settled","aborted":false}'
                    exit ;;
                *'"status":"candidate"'*|*'"status":"research"'*) node "$HOME/delegate.cjs" "$result" ;;
            esac"#,
        )
        .replacen(
            "set -eu",
            r#"set -eu
for arg do
    if [ "$arg" = --no-session ]; then exec node "$HOME/session.cjs" "$@"; fi
done"#,
            1,
        )
        .replacen(
            r#"case "$result:$frame" in"#,
            r#"result=$(node "$HOME/session.cjs" "$session_file" "$session_id" "$request" "$result")
            case "$result:$frame" in"#,
            1,
        );
    fs::write(
        home.join("session.cjs"),
        include_str!("fixtures/workflow-development/session.cjs"),
    )?;
    fs::write(
        home.join("delegate.cjs"),
        include_str!("fixtures/workflow-development/delegate.cjs"),
    )?;
    fs::write(home.join("pi"), script)?;
    Ok(())
}

fn isolated(goal: &str, exercise: fn(Project) -> Result<()>) -> Result<()> {
    support::isolated("repo", env::var_os("PATH").context("PATH")?, |home| {
        fs::create_dir(home.join("repo/src"))?;
        install_fixture(home)?;
        exercise(Project::new(home.to_owned(), goal)?)
    })
}

fn git(args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).output()?;
    ensure!(output.status.success(), "git {args:?}: {output:?}");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

struct Project {
    home: PathBuf,
    store: Store,
    id: String,
    base: String,
}

impl Project {
    fn new(home: PathBuf, goal: &str) -> Result<Self> {
        let repo = home.join("repo");
        fs::write(repo.join("src/answer.txt"), "initial\n")?;
        git(&["init", "-q", "--template="])?;
        git(&["config", "user.name", "Fixture"])?;
        git(&["config", "user.email", "test@example.invalid"])?;
        git(&["add", "src/answer.txt"])?;
        git(&["commit", "-qm", "baseline"])?;
        let base = git(&["rev-parse", "HEAD"])?;
        fs::write(
            repo.join(".loop.toml"),
            format!(
                r#"
[project]
allowed_paths = ['src/**']
[pi]
binary = {}
model = 'fixture/offline'
[checks.answer]
argv = ['/bin/sh', '-ec', 'git rev-parse HEAD >> "$HOME/checks"; value=$(cat src/answer.txt); test "$value" = 42; echo "ORBITA_ASSERTION answer_value pass $value"']
"#,
                json!(home.join("pi"))
            ),
        )?;
        let rt = Runtime::open(&repo)?;
        let added = rt.start_workflow(Path::new(DEVELOPMENT), goal, false)?;
        assert_eq!(added.workflow_definition()?["entry"], "developer");
        Ok(Self {
            home,
            store: rt.store,
            id: added.id,
            base,
        })
    }

    fn fixture_calls(&self, name: &str) -> Result<Vec<Value>> {
        fs::read_to_string(self.home.join(name))?
            .lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    fn events(&self, id: &str, kind: &str) -> Result<Vec<Value>> {
        self.store
            .read(|db| db.events(Some(id), 100, None, Some(kind)))
    }

    fn has_handoff(&self, id: &str) -> Result<bool> {
        let rt = Runtime::open(&self.home.join("repo"))?;
        let choices: Vec<_> = actions::list(&rt, id)?
            .into_iter()
            .filter(|action| action["input"] == "workflow")
            .collect();
        assert!(choices.len() <= 1, "{choices:?}");
        let hooks = self.events(id, "workflow_hook")?;
        let offers: Vec<_> = hooks
            .iter()
            .map(|e| &e["data"])
            .filter(|data| data["receipt"]["handler"] == "offer_handoff")
            .collect();
        assert_eq!(offers.len(), choices.len(), "{offers:?}");
        if let Some(choice) = choices.first() {
            assert_eq!(choice["confirm"], true);
            assert_eq!(offers[0]["event"], "after_workflow");
            assert_eq!(offers[0]["receipt"]["state"], "checked");
            assert_eq!(offers[0]["receipt"]["passed"], true);
            let tasks = self.store.read(|db| db.all(false))?;
            let roots: Vec<_> = tasks
                .iter()
                .filter(|t| t.parent_id.is_none())
                .map(|t| t.id.as_str())
                .collect();
            assert_eq!(roots, [id]);
            orbita::string(choice, "token")?;
        }
        Ok(!choices.is_empty())
    }

    fn step(&self, id: &str, phase: &str) -> Result<Value> {
        let tick = Runtime::open(&self.home.join("repo"))?
            .run_local_once()?
            .context("scheduler stopped")?;
        let task = self.store.get(id)?;
        ensure!(
            tick["progressed"] == true && task.phase == phase,
            "expected {phase}, got {} on {tick}: {} {}. Recent events: {:?}",
            task.phase,
            task.data["action_error"],
            task.data["block"],
            self.store.read(|db| db.events(Some(id), 4, None, None))?
        );
        Ok(task.data)
    }
}

#[test]
fn sample_returns_the_draft_before_checks_and_review_of_the_corrected_commit() -> Result<()> {
    isolated(
        "Return 42 in src/answer.txt with 3 independent reviews.",
        verify_revision,
    )
}

fn verify_revision(project: Project) -> Result<()> {
    let home = &project.home;
    let repo = home.join("repo");
    let id = project.id.as_str();
    let base = project.base.as_str();
    let step = |phase: &str| project.step(id, phase);
    let events = |kind: &str| project.events(id, kind);
    step("implement")?;
    let rejected = step("implement")?;
    let revision = &rejected["workflow_revision"];
    assert_eq!(revision["count"], 1, "{}", rejected["action_error"]);
    assert_eq!(revision["checkpoint"], rejected["checkpoint"]);
    let draft = rejected["checkpoint"]
        .as_str()
        .context("rejected checkpoint")?;
    assert_eq!(
        git(&["show", &format!("{draft}:src/answer.txt")])?,
        "first-attempt"
    );
    for key in ["candidate", "validation", "review"] {
        assert!(rejected[key].is_null());
    }
    assert!(events("workflow_engine_handoff")?.is_empty());
    assert!(!home.join("checks").exists());
    assert!(
        !events("pi_session")?
            .iter()
            .any(|e| e["data"]["phase"] == "review")
    );

    let revised = step("check")?;
    let head = revised["candidate"].as_str().context("candidate commit")?;
    assert_eq!(git(&["rev-parse", &format!("{head}^")])?, draft);
    assert_eq!(git(&["show", &format!("{head}:src/answer.txt")])?, "42");
    let hooks = events("workflow_hook")?;
    let samples: Vec<_> = hooks
        .iter()
        .map(|e| &e["data"])
        .filter(|e| e["receipt"]["handler"] == "sample")
        .rev()
        .collect();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0]["receipt"]["passed"], false);
    assert_eq!(samples[0]["receipt"]["feedback"], revision["feedback"]);
    assert_eq!(samples[1]["receipt"]["passed"], true);
    assert_eq!(samples[0]["workflow_role"], "developer");
    assert_eq!(samples[1]["workflow_role"], "developer");
    assert!(samples[0]["session_id"].is_string());
    assert_eq!(samples[0]["session_id"], samples[1]["session_id"]);
    assert_ne!(samples[0]["source"], samples[1]["source"]);
    let handoffs = events("workflow_engine_handoff")?;
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0]["data"]["source"], samples[1]["source"]);
    assert_eq!(
        handoffs[0]["data"]["stages"],
        json!(["run_checks", "agent:code_reviewer"])
    );

    let checked = step("review")?;
    let validation = &checked["validation"];
    assert_eq!(validation["head"], head);
    assert_eq!(validation["base"], base);
    let answer = &validation["checks"]["answer"];
    assert_eq!(answer["exit"], 0);
    assert_eq!(answer["assertions"]["answer_value"]["observed"], "42");
    assert_eq!(fs::read_to_string(home.join("checks"))?.trim(), head);
    assert!(checked["review"].is_null());

    assert!(!project.has_handoff(id)?);
    let done = step("done")?;
    assert!(project.has_handoff(id)?);
    assert_eq!(done["candidate"], head);
    let review = &done["review"];
    assert_eq!(review["head"], head);
    assert_eq!(review["base"], base);
    assert_eq!(review["verdict"], "approve");
    assert!(review["evidence_digest"].is_string());
    let directions = review["directions"]
        .as_array()
        .context("review directions")?;
    assert_eq!(directions.len(), 3);
    let sessions = events("pi_session")?;
    let mut reviewers = BTreeSet::new();
    for receipt in directions {
        assert!(reviewers.insert(receipt["session"].as_str().context("review session")?));
        assert_eq!(receipt["verdict"], "approve");
        assert_eq!(receipt["head"], head);
        assert_eq!(receipt["evidence_digest"], review["evidence_digest"]);
        assert_eq!(receipt["acceptance"][0]["state"], "verified");
        assert_eq!(
            receipt["acceptance"][0]["evidence"]["path"],
            "src/answer.txt"
        );
        assert_eq!(receipt["acceptance"][0]["evidence"]["line"], 1);
        let reviewer = sessions
            .iter()
            .map(|e| &e["data"])
            .find(|e| e["phase"] == "review" && e["session_id"] == receipt["session"])
            .context("independent review")?;
        assert_eq!(reviewer["workflow_role"], "code_reviewer");
        assert_ne!(samples[0]["session_id"], reviewer["session_id"]);
    }
    let task = project.store.get(id)?;
    let policy = done["policy"].as_str().context("policy")?;
    assert!(review_matches(&task, policy));
    let mut changed = task.clone();
    changed.data["validation"]["checks"]["answer"]["assertions"]["answer_value"]["observed"] =
        json!("first-attempt");
    assert!(!review_matches(&changed, policy), "stale check evidence");
    for field in ["base", "candidate"] {
        let mut stale = task.clone();
        stale.data[field] = json!(draft);
        assert!(!review_matches(&stale, policy), "stale {field}");
    }
    assert_eq!(git(&["rev-parse", "HEAD"])?, base);
    assert_eq!(
        fs::read_to_string(repo.join("src/answer.txt"))?,
        "initial\n"
    );
    Ok(())
}

#[test]
fn researcher_receives_the_approved_implementation_before_integration_review() -> Result<()> {
    isolated(
        "Investigate the answer contract and deliver 42 in src/answer.txt.",
        verify_research,
    )
}

fn verify_research(p: Project) -> Result<()> {
    let root = &p.id;
    let initial = p.step(root, "plan")?;
    assert_eq!(
        initial["research_frame"]["analysts"][0]["role"], "researcher",
        "{}",
        initial["action_error"]
    );
    let split = p.step(root, "children")?;
    let child = split["active_child"]
        .as_str()
        .context("implementation task")?;
    assert_eq!(split["children"], json!([child]));
    let calls = p.fixture_calls("delegations.jsonl")?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["args"]["role"], "researcher");
    assert_eq!(calls[1]["args"]["role"], "implementer");
    assert_eq!(calls[1]["delegation"]["task_id"], child);
    assert_eq!(
        calls[1]["delegation"]["thread_id"],
        split["research_implementations"][0]
    );
    let job = p.store.get(child)?;
    assert_eq!(job.parent_id.as_ref(), Some(root));
    assert_eq!(job.data["workflow_role"], "implementer");
    assert_eq!(job.data["agent_workflow"], initial["agent_workflow"]);
    p.step(child, "implement")?;
    let submitted = p.step(child, "check")?;
    let implementation = p.fixture_calls("implementation.jsonl")?;
    assert_eq!(implementation.len(), 2);
    let original = calls[0]["args"]["task"]
        .as_str()
        .context("research brief")?;
    for launch in &implementation {
        let prompt = launch["prompt"].as_str().context("implementation prompt")?;
        assert!(!prompt.contains("Cite the approved commit"), "{prompt}");
    }
    let research = p.fixture_calls("research.jsonl")?;
    let research_thread = &research[0]["session"];
    let implementation_thread = &implementation[1]["session"];
    assert_ne!(*research_thread, calls[0]["delegation"]["thread_id"]);
    assert_ne!(*implementation_thread, calls[1]["delegation"]["thread_id"]);
    let tools = p.fixture_calls("thread-tools.jsonl")?;
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0]["args"]["thread_id"], "parent");
    assert_eq!(tools[1]["args"]["thread_id"], *research_thread, "{tools:?}");
    assert_eq!(
        tools[0]["result"]["messages"],
        tools[1]["result"]["messages"]
    );
    for read in &tools[..2] {
        assert_eq!(read["name"], "thread_read");
        assert_eq!(read["role"], "implementer");
        let result = &read["result"];
        assert_eq!(result["thread_id"], *research_thread);
        assert_eq!(result["role"], "researcher");
        assert!(
            result["messages"]
                .as_array()
                .context("researcher messages")?
                .iter()
                .any(|m| m["text"] == original),
            "{result}"
        );
    }
    let sent = &tools[2];
    assert_eq!(sent["name"], "thread_send");
    assert_eq!(sent["args"]["to"], "parent");
    assert_eq!(sent["result"]["to"], *research_thread);
    let progress = &sent["result"]["message_id"];
    assert!(progress.is_i64());
    let head = submitted["candidate"].as_str().context("child candidate")?;
    assert_eq!(git(&["show", &format!("{head}:src/answer.txt")])?, "42");
    let handoffs = p.events(child, "workflow_engine_handoff")?;
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0]["data"]["stages"], json!(["run_checks"]));
    let checked = p.step(child, "review")?;
    assert_eq!(checked["validation"]["checks"]["answer"]["exit"], 0);
    assert_eq!(fs::read_to_string(p.home.join("checks"))?.trim(), head);
    assert!(p.events(root, "workflow_result_returned")?.is_empty());
    let approved = p.step(child, "done")?;
    assert!(!p.has_handoff(child)?);
    assert_eq!(approved["review"]["head"], head);
    let policy = approved["policy"].as_str().context("policy")?;
    let accepted = p.store.get(child)?;
    assert!(review_matches(&accepted, policy));
    let child_sessions = p.events(child, "pi_session")?;
    let owner = p.store.get(root)?;
    assert_eq!(owner.phase, "plan");
    assert_eq!(owner.data["checkpoint"], head);
    let returned = p.events(root, "workflow_result_returned")?;
    assert_eq!(returned.len(), 1);
    assert_eq!(
        returned[0]["data"]["result_ref"],
        format!("implementation:{child}:{}:{head}", job.revision)
    );
    assert_eq!(
        returned[0]["data"]["parent_id"],
        calls[0]["delegation"]["thread_id"]
    );
    assert_eq!(
        returned[0]["data"]["node_id"],
        calls[1]["delegation"]["thread_id"]
    );
    assert_eq!(returned[0]["data"]["task_id"], child);
    let resumed = p.step(root, "plan")?;
    let research = p.fixture_calls("research.jsonl")?;
    assert_eq!(research.len(), 2);
    assert_eq!(research[0]["session"], research[1]["session"]);
    let prompt = research[1]["prompt"]
        .as_str()
        .context("resumed research prompt")?;
    assert!(prompt.contains(head) && prompt.contains(child), "{prompt}");
    assert!(
        prompt.contains(
            sent["args"]["message"]
                .as_str()
                .context("progress message")?
        ),
        "{prompt}"
    );
    let reads = p.fixture_calls("thread-tools.jsonl")?;
    assert_eq!(
        reads.len(),
        10,
        "last thread tool reply: {:?}",
        reads.last()
    );
    assert_eq!(reads[3]["args"]["thread_id"], *implementation_thread);
    assert_eq!(reads[4]["args"]["thread_id"], child);
    for lookup in &reads[3..5] {
        assert_eq!(lookup["role"], "researcher");
        let page = &lookup["result"];
        assert_eq!(page["task_id"], child, "{lookup}");
        assert_eq!(page["thread_id"], *implementation_thread);
        assert_eq!(page["parent_id"], *research_thread);
        assert_eq!(page["title"], job.spec["title"]);
        assert_eq!(page["title"], page["result"]["title"]);
        assert_eq!(page["result"]["task_id"], child);
        assert_eq!(page["result"]["thread_id"], *implementation_thread);
        assert_eq!(page["result"]["candidate"], head);
        assert_eq!(
            page["result"]["result_ref"],
            returned[0]["data"]["result_ref"]
        );
    }
    let reply = &reads[5];
    let confirmation = &reads[7];
    assert_eq!(reply["args"]["to"], *implementation_thread);
    assert_eq!(reply["args"]["reply_to"], *progress);
    assert_eq!(confirmation["args"]["to"], child);
    assert!(confirmation["args"].get("reply_to").is_none());
    let reply_id = &reply["result"]["message_id"];
    let confirmation_id = &confirmation["result"]["message_id"];
    assert_ne!(reply_id, confirmation_id);
    for send in [reply, confirmation] {
        assert_eq!(send["role"], "researcher");
        assert_eq!(send["name"], "thread_send");
        assert_eq!(send["result"]["to"], *implementation_thread);
        assert_eq!(send["result"]["delivery"], "recorded");
        let id = &send["result"]["message_id"];
        assert!(id.is_i64() && id != progress);
    }
    assert_eq!(reads[6]["args"]["thread_id"], *implementation_thread);
    assert_eq!(reads[8]["args"]["thread_id"], child);
    assert_eq!(reads[9]["args"]["thread_id"], *implementation_thread);
    for (send, readback) in [
        (reply, &reads[6]),
        (confirmation, &reads[8]),
        (confirmation, &reads[9]),
    ] {
        let id = &send["result"]["message_id"];
        assert_eq!(readback["name"], "thread_read");
        assert_eq!(readback["args"]["view"], "messages");
        assert_eq!(readback["args"]["message_id"], *id);
        let messages = readback["result"]["messages"]
            .as_array()
            .context("recorded messages")?;
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert_eq!(message["message_id"], *id);
        assert_eq!(message["reply_to"], send["args"]["reply_to"]);
        assert_eq!(message["sender"], *research_thread);
        assert_eq!(message["recipient"], *implementation_thread);
        assert_eq!(message["text"], send["args"]["message"]);
        assert_ne!(message["delivery_state"], "observed");
    }
    assert_eq!(p.store.get(child)?.phase, "done");
    let report = &resumed["research_ideas"][0]["result"];
    assert!(report["submission_id"].is_string());
    assert!(
        report["notes"]
            .as_str()
            .context("research report")?
            .contains(head),
        "{report}"
    );
    let combined = p.step(root, "check")?;
    assert_eq!(
        combined["integration_plan"],
        format!("Integrate the independently approved answer at {head}.")
    );
    let integrated = p.step(root, "review")?;
    assert_eq!(integrated["validation"]["integration"][0]["head"], head);
    let delivered = p.step(root, "done")?;
    assert!(p.has_handoff(root)?);
    assert_eq!(delivered["candidate"], head);
    assert!(review_matches(&p.store.get(root)?, policy));
    assert_eq!(
        p.store.get(child)?,
        accepted,
        "reply changed the approved task"
    );
    assert_eq!(p.events(child, "pi_session")?, child_sessions);
    assert_ne!(
        delivered["review"]["session"],
        approved["review"]["session"]
    );
    assert_eq!(
        fs::read_to_string(p.home.join("checks"))?,
        format!("{head}\n{head}\n")
    );
    // A reference in the result ledger alone cannot acknowledge delivery. The
    // recipient must actually receive it on the corresponding Pi session.
    let results = p.events(root, "workflow_result_returned")?;
    assert_eq!(results.len(), 2);
    let integrated = p.events(root, "research_integrated")?;
    assert_eq!(integrated.len(), 1);
    let deliveries = p.events(root, "orch_message_delivery")?;
    assert!(
        results
            .iter()
            .all(|event| event["data"]["message_id"] != *progress
                && event["data"]["message_id"] != *reply_id
                && event["data"]["message_id"] != *confirmation_id)
    );
    assert!(
        !deliveries.iter().any(|event| {
            let data = &event["data"];
            data["status"] == "observed"
                && data["ids"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(reply_id) || ids.contains(confirmation_id))
        }),
        "recorded message was reported as delivered"
    );
    let observed = |id: &Value, session: &Value| {
        deliveries.iter().any(|event| {
            let data = &event["data"];
            data["status"] == "observed"
                && data["session_id"] == *session
                && data["ids"].as_array().is_some_and(|ids| ids.contains(id))
        })
    };
    assert!(
        observed(progress, &research[1]["session"]),
        "progress delivery missing: {deliveries:?}"
    );
    for (reference, recipient) in [
        (&returned[0]["data"]["result_ref"], &research[1]["session"]),
        (&report["submission_id"], &integrated[0]["data"]["session"]),
    ] {
        let result = results
            .iter()
            .find(|event| event["data"]["result_ref"] == *reference)
            .context("returned result")?;
        let id = &result["data"]["message_id"];
        assert!(
            observed(id, recipient),
            "missing delivery for {reference} to {recipient}: {deliveries:?}"
        );
    }
    Ok(())
}
