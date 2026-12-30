//! Exercise code-origin workflow handoffs through the local host, with only Pi simulated.
mod support;

use std::{
    env, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime, engine::review_matches, store::Task, string, workflow::actions,
    workspace::git_text as git,
};
use rusqlite::params;
use serde_json::{Value, json};

const GOAL: &str = "Set the initial answer to 42 in src/answer.txt.";
const BRIEF: &str = "Document the reviewed answer in proposal.md.";

fn isolated(test: fn(&Runtime) -> Result<()>) -> Result<()> {
    support::isolated("repo", env::var_os("PATH").context("PATH")?, |home| {
        let rt = project(home)?;
        ensure!(rt.store.directory.starts_with(home));
        test(&rt)
    })
}

fn project(home: &Path) -> Result<Runtime> {
    let repo = home.join("repo");
    git(&repo, &["init", "-q", "--template=", "-b", "empty"])?;
    git(&repo, &["config", "user.name", "Fixture"])?;
    git(&repo, &["config", "user.email", "fixture@example.invalid"])?;
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()?;
    import.stdin.take().context("git import")?.write_all(
        b"commit refs/heads/main\n\
          committer Fixture <fixture@example.invalid> 1700000000 +0000\n\
          data 8\nbaseline\n\
          M 100644 inline src/answer.txt\ndata 8\ninitial\n\ndone\n",
    )?;
    ensure!(import.wait()?.success(), "git import failed");
    git(&repo, &["switch", "-q", "main"])?;
    let document = include_str!("fixtures/brainstorm.cjs").replace(
        "const text = respond();",
        include_str!("fixtures/workflow-followup/answer.cjs"),
    );
    let pi = include_str!("fixtures/pi.sh").replace("/*BRAINSTORM_FIXTURE*/", &document);
    fs::write(home.join("pi"), pi)?;
    fs::write(
        repo.join(".loop.toml"),
        format!(
            r#"
[project]
allowed_paths = ['src/**', 'proposal.md']
[run]
retries = 1
[pi]
binary = {}
model = 'fixture/offline'
[checks.answer]
argv = ['/bin/sh', '-ec', 'value=$(cat src/answer.txt); test "$value" = 42; echo "ORBITA_ASSERTION answer_value pass $value"']
"#,
            json!(home.join("pi"))
        ),
    )?;
    Runtime::open(&repo)
}

fn start(rt: &Runtime, goal: &str, offer: bool) -> Result<Task> {
    let mut source = json!({"name":"Answer repair shop", "entry":"maker", "hooks":{}, "roles":{
        "maker":{"prompt":"Correct the requested answer.", "hooks":{"after_agent":[
            {"handler":"run_checks"}, {"handler":"agent:inspector"}]}},
        "inspector":{"prompt":"Independently verify the answer against the check."}
    }});
    if offer {
        source["hooks"] = json!({"after_workflow":[{"handler":"offer_handoff"}]});
    }
    let file = rt.root.join("origin.json");
    fs::write(&file, serde_json::to_vec(&source)?)?;
    let task = rt.start_workflow(&file, goal, false)?;
    fs::remove_file(file)?;
    assert!(task.mode.is_development());
    assert_eq!(task.workflow_definition()?, &source);
    Ok(task)
}

fn destination(rt: &Runtime) -> Result<Value> {
    let file = rt.root.join("chosen.json");
    let definition = json!({"name":"Field notes", "entry":"scribe", "roles":{
        "scribe":{"prompt":"Explain the reviewed implementation.","hooks":{"after_agent":[{"handler":"agent:proofreader"}]}},
        "proofreader":{"prompt":"Verify the explanation against the source."}
    }});
    fs::write(&file, serde_json::to_vec(&definition)?)?;
    Ok(json!({"workflow":file,"text":BRIEF}))
}

fn offers(rt: &Runtime, id: &str) -> Result<Vec<Value>> {
    Ok(actions::list(rt, id)?
        .into_iter()
        .filter(|card| card["input"] == "workflow")
        .collect())
}

fn step(rt: &Runtime, id: &str, phase: &str) -> Result<Task> {
    let tick = Runtime::open(&rt.root)?.run_local_once()?;
    let current = rt.store.get(id)?;
    ensure!(
        current.phase == phase,
        "expected {phase}, got {} on {tick:?}: {} {}. Recent events: {:?}",
        current.phase,
        current.data["action_error"],
        current.data["block"],
        rt.store.read(|db| db.events(Some(id), 4, None, None))?
    );
    Ok(current)
}

fn approved(rt: &Runtime, offer: bool) -> Result<Task> {
    let id = start(rt, GOAL, offer)?.id;
    for phase in ["implement", "check", "review"] {
        step(rt, &id, phase)?;
        assert!(offers(rt, &id)?.is_empty(), "premature offer at {phase}");
    }
    let done = step(rt, &id, "done")?;
    let head = string(&done.data, "candidate")?;
    assert_eq!(done.data["validation"]["head"], head);
    assert_eq!(
        done.data["validation"]["checks"]["answer"]["assertions"]["answer_value"]["observed"],
        "42"
    );
    assert_eq!(done.data["review"]["head"], head);
    assert_eq!(done.data["review"]["verdict"], "approve");
    assert!(review_matches(&done, &rt.settings.policy));
    assert_eq!(
        git(&rt.root, &["show", &format!("{head}:src/answer.txt")])?,
        "42"
    );
    assert_eq!(
        fs::read_to_string(rt.root.join("src/answer.txt"))?,
        "initial\n"
    );
    assert_eq!(
        rt.store.read(|db| db.all(false))?.as_slice(),
        std::slice::from_ref(&done)
    );
    Ok(done)
}

fn ending(rt: &Runtime, source: &Task) -> Result<Vec<Value>> {
    let events = |kind| {
        rt.store
            .read(|db| db.events(Some(&source.id), 20, None, Some(kind)))
    };
    let ended = events("workflow_ended")?;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["data"]["generation"], source.generation);
    assert_eq!(ended[0]["data"]["phase"], source.phase);
    Ok(events("workflow_hook")?
        .into_iter()
        .filter(|e| e["data"]["receipt"]["handler"] == "offer_handoff")
        .collect())
}

fn offered(rt: &Runtime, source: &Task) -> Result<(String, Value)> {
    let receipts = ending(rt, source)?;
    let [event] = receipts.as_slice() else {
        anyhow::bail!("expected one handoff receipt: {receipts:?}")
    };
    let data = &event["data"];
    assert_eq!(data["event"], "after_workflow");
    assert_eq!(data["source"], source.id);
    assert_eq!(data["status"], "completed");
    assert_eq!(data["workflow_role"], "maker");
    assert_eq!(data["receipt"]["state"], "checked");
    assert_eq!(data["receipt"]["passed"], true);
    let cards = offers(rt, &source.id)?;
    let [card] = cards.as_slice() else {
        anyhow::bail!("expected one offer: {cards:?}")
    };
    assert_eq!(card["confirm"], true);
    Ok((string(card, "token")?.to_owned(), event.clone()))
}

#[test]
fn checked_code_can_start_the_selected_document_workflow() -> Result<()> {
    isolated(|rt| {
        let source = approved(rt, true)?;
        let (token, _) = offered(rt, &source)?;
        let input = destination(rt)?;
        let path = Path::new(string(&input, "workflow")?);
        let snapshot = rt.preflight_workflow(path, false)?;
        for invalid in [json!({}), json!({"text":BRIEF}), json!({"workflow":path})] {
            assert!(actions::apply(rt, &source.id, &token, &invalid).is_err());
        }
        assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
        let next = actions::apply(&Runtime::open(&rt.root)?, &source.id, &token, &input)?;
        assert_eq!(actions::apply(rt, &source.id, &token, &input)?.id, next.id);
        assert_eq!(rt.store.read(|db| db.all(false))?.len(), 2);
        fs::remove_file(path)?;
        assert_ne!(next.id, source.id);
        assert!(rt.store.pi_sessions(&next.id)?.is_empty());
        assert_eq!(rt.store.get(&source.id)?, source);
        assert_eq!(next.spec["objective"], BRIEF);
        assert!(next.parent_id.is_none());
        assert!(next.mode.is_brainstorming());
        assert_eq!(next.data["agent_workflow"], snapshot);
        assert_eq!(next.workflow_definition()?["entry"], "scribe");
        let origin = &next.data["workflow_source"];
        assert_eq!(origin["task_id"], source.id);
        assert_eq!(origin["candidate"], source.data["candidate"]);
        assert_eq!(origin["base"], source.data["base"]);
        assert_eq!(
            origin["evidence_digest"],
            source.data["review"]["evidence_digest"]
        );
        assert_ne!(
            rt.store.task_worktree_directory(&next)?,
            rt.store.task_worktree_directory(&source)?
        );
        let mut delivered = next;
        for _ in 0..12 {
            Runtime::open(&rt.root)?.run_local_once()?;
            delivered = rt.store.get(&delivered.id)?;
            ensure!(
                delivered.data["action_error"].is_null(),
                "{}",
                delivered.data["action_error"]
            );
            if delivered.phase == "done" {
                break;
            }
        }
        assert_eq!(delivered.phase, "done", "{}", delivered.data["block"]);
        let head = string(&source.data, "candidate")?;
        assert_eq!(
            delivered.data["brainstorm_documents"]["proposal.md"],
            format!("The answer at {head} is 42.\n")
        );
        assert_eq!(rt.store.get(&source.id)?, source);
        Ok(())
    })
}

#[test]
fn handoff_rechecks_the_receipt_at_selection_and_before_execution() -> Result<()> {
    isolated(|rt| {
        let source = approved(rt, true)?;
        let (token, event) = offered(rt, &source)?;
        let input = destination(rt)?;
        let replace_receipt = |data: &Value| {
            rt.store.write(|db| {
                let changed = db.execute(
                    "UPDATE events SET data=?1 WHERE id=?2 AND task_id=?3 AND kind='workflow_hook'",
                    params![data, event["id"], source.id],
                )?;
                assert_eq!(changed, 1);
                Ok(())
            })
        };
        for field in ["/version", "/receipt/binding", "/receipt/passed"] {
            let mut data = event["data"].clone();
            let value = data.pointer_mut(field).context("missing receipt field")?;
            *value = if value.is_boolean() {
                json!(false)
            } else {
                json!("mismatched")
            };
            replace_receipt(&data)?;
            assert!(
                offers(rt, &source.id)?.is_empty(),
                "offered with stale {field}"
            );
            assert!(
                actions::apply(rt, &source.id, &token, &input).is_err(),
                "applied with stale {field}"
            );
            assert_eq!(
                rt.store.read(|db| db.all(false))?.as_slice(),
                std::slice::from_ref(&source)
            );
        }
        replace_receipt(&event["data"])?;
        assert_eq!(offered(rt, &source)?, (token.clone(), event.clone()));
        let next = actions::apply(rt, &source.id, &token, &input)?;
        // Keep the successful event intact but lose the corresponding replay ledger.
        let key = string(&event["data"], "key")?;
        rt.store.write(|db| {
            let changed = db.execute(
                "UPDATE metadata SET value='{}' WHERE key LIKE 'workflow:boundary:%'
                 AND EXISTS (SELECT 1 FROM json_each(metadata.value) WHERE key=?1)",
                [key],
            )?;
            assert_eq!(changed, 1);
            Ok(())
        })?;
        assert_eq!(ending(rt, &source)?, [event]);
        assert!(offers(rt, &source.id)?.is_empty());
        assert!(actions::apply(rt, &source.id, &token, &input).is_err());
        let blocked = step(rt, &next.id, "blocked")?;
        assert_eq!(blocked.data["block"]["reason"], "design_evidence_changed");
        assert!(rt.store.pi_sessions(&next.id)?.is_empty());
        assert_eq!(rt.store.read(|db| db.all(false))?.len(), 2);
        Ok(())
    })
}

fn no_offer(rt: &Runtime, task: &Task) -> Result<()> {
    assert!(ending(rt, task)?.is_empty());
    assert!(offers(rt, &task.id)?.is_empty());
    assert_eq!(
        rt.store.read(|db| db.all(false))?.as_slice(),
        std::slice::from_ref(task)
    );
    Ok(())
}

#[test]
fn successful_review_without_a_declared_hook_has_no_handoff() -> Result<()> {
    isolated(|rt| no_offer(rt, &approved(rt, false)?))
}

#[test]
fn exhausted_check_repairs_never_offer_a_handoff() -> Result<()> {
    isolated(|rt| {
        let id = start(rt, "Repeated assertion fixture", true)?.id;
        for phase in ["implement", "check", "implement", "check"] {
            step(rt, &id, phase)?;
        }
        let failed = step(rt, &id, "blocked")?;
        assert_eq!(failed.data["block"]["reason"], "repair_limit");
        no_offer(rt, &failed)
    })
}

#[test]
fn recovery_of_external_cancellation_does_not_offer_the_candidate() -> Result<()> {
    isolated(|rt| {
        let id = start(rt, GOAL, true)?.id;
        step(rt, &id, "implement")?;
        let candidate = step(rt, &id, "check")?;
        assert!(candidate.data["candidate"].is_string());
        // Model an external cancellation committed before the runtime sweeps endings.
        rt.store.update(&id, |db| {
            let changed = db.execute(
                "UPDATE tasks SET phase='cancelled', generation=generation+1 WHERE id=?1 AND generation=?2",
                params![id, candidate.generation],
            )?;
            assert_eq!(changed, 1);
            Ok(())
        })?;
        no_offer(rt, &step(rt, &id, "cancelled")?)
    })
}
