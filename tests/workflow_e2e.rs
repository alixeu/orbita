//! Each scenario runs its steps in fresh libtest processes sharing only a
//! disposable HOME and Git repository. Only the Pi RPC peer is simulated.
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime, string,
    workflow::{chat, config, decision},
};
use serde_json::{Value, json};

const BRAINSTORM: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/workflows/brainstorming.yaml"
);
const DEVELOPMENT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/workflows/development.yaml"
);

const MODEL: &str = "fixture/offline";
const STEP: &str = "PI_WORKFLOW_E2E_STEP";

struct Project {
    home: PathBuf,
    repo: PathBuf,
}

type Step = fn(&Project, Value) -> Result<Value>;

// Re-run only this test. The parent never changes its own environment or opens
// the library. A result file proves --exact actually ran the requested step.
fn scenario(steps: &[Step]) -> Result<()> {
    if let Ok(step) = env::var(STEP) {
        let index: usize = step.parse()?;
        let repo = env::current_dir()?;
        let home = env::home_dir().context("missing fixture HOME")?;
        ensure!(home.join("repo") == repo, "expected isolated checkout");
        let input = serde_json::from_slice(&fs::read(home.join(step))?)?;
        let project = Project { home, repo };
        let result = steps[index](&project, input)?;
        fs::write(
            project.home.join((index + 1).to_string()),
            serde_json::to_vec(&result)?,
        )?;
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    let repo = home.join("repo");
    fs::create_dir(&repo)?;
    let path = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(std::iter::once(home.clone()).chain(env::split_paths(&path)))?;
    let command = |executable: &Path| {
        let mut cmd = Command::new(executable);
        cmd.current_dir(&repo)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", &path)
            .env("USER", "fixture")
            .env("LANG", "en_US.UTF-8")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PI_OFFLINE", "1");
        cmd
    };
    let init = command(Path::new("git"))
        .args(["init", "-q", "--template="])
        .output()?;
    ensure!(init.status.success(), "{init:?}");
    for binary in ["pi", "gh"] {
        let path = home.join(binary);
        fs::write(
            &path,
            "#!/bin/sh\necho \"$0\" >> \"$HOME/attempts\"\nexit 99\n",
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    fs::write(home.join("0"), "null")?;
    let current = std::thread::current();
    let test = current.name().context("missing test name")?;
    for index in 0..steps.len() {
        let output = command(&env::current_exe()?)
            .args(["--exact", test, "--nocapture"])
            .env(STEP, index.to_string())
            .output()?;
        ensure!(
            output.status.success() && home.join((index + 1).to_string()).is_file(),
            "{test} step {index} ({})\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(!home.join("attempts").exists());
    Ok(())
}

impl Project {
    fn message(&self, thread: Option<&str>, model: Option<&str>, message: &str) -> Result<Value> {
        chat::turn(&self.repo, thread, model, Some(message), None, false)
    }

    fn history(&self, thread: &str) -> Result<Value> {
        chat::turn(&self.repo, Some(thread), None, None, None, false)
    }

    fn assert_no_project(&self) {
        assert!(!self.repo.join(".git/pi-loop-id").exists());
        assert!(!self.home.join(".loopllm/projects").exists());
    }

    fn use_fake_pi(&self) -> Result<()> {
        fs::write(self.home.join("pi"), include_str!("workflow_e2e/pi.py"))?;
        Ok(())
    }

    fn prompts(&self) -> Result<Vec<Value>> {
        fs::read_to_string(self.home.join("prompts.jsonl"))?
            .lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    fn configure_tasks(&self) -> Result<()> {
        fs::write(
            self.repo.join(".loop.toml"),
            "[pi]\nmodel='fixture/offline'\n[checks.unit]\nargv=['/bin/sh','-c','test -f src/answer.txt']\n",
        )?;
        Ok(())
    }
}

fn rejected<T>(result: Result<T>, hints: &[&str]) {
    let message = format!("{:#}", result.err().expect("unexpected success"));
    for hint in hints {
        assert!(message.contains(hint), "expected {hint:?} in {message}");
    }
}

#[test]
fn ordinary_turns_resume_without_configuration_or_a_root_task() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            let empty = chat::turn(&p.repo, None, None, None, None, false)?;
            assert_eq!(empty["messages"], json!([]));
            assert!(!p.home.join("prompts.jsonl").exists());
            Ok(empty)
        },
        |p, empty| {
            let thread = string(&empty, "thread_id")?;
            let first = p.message(Some(thread), Some(MODEL), "帮我想想 violet-73")?;
            assert_eq!(first["thread_id"], thread);
            assert_eq!(first["text"], "first-reply");
            assert_eq!(first["model"], MODEL);
            assert_eq!(first["usage"]["total"], 20);
            assert!(first["run_id"].is_string());
            assert_eq!(first["tasks"], json!([]));
            assert!(!p.repo.join(".loop.toml").exists());

            Ok(first)
        },
        |p, first| {
            let thread = string(&first, "thread_id")?;
            let next = p.message(Some(thread), None, "What was the code?")?;
            assert_eq!(next["thread_id"], thread);
            assert_ne!(next["run_id"], first["run_id"]);
            assert_eq!(next["text"], "seen-violet");

            Ok(next)
        },
        |p, next| {
            let resumed = p.history(string(&next, "thread_id")?)?;
            assert_eq!(resumed["tasks"], json!([]));
            let messages = resumed["messages"].as_array().context("missing messages")?;
            let transcript: Vec<_> = messages
                .iter()
                .map(|msg| (&msg["role"], &msg["text"]))
                .collect();
            assert_eq!(
                json!(transcript),
                json!([
                    ["user", "帮我想想 violet-73"],
                    ["assistant", "first-reply"],
                    ["user", "What was the code?"],
                    ["assistant", "seen-violet"]
                ])
            );
            let calls = p.prompts()?;
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["session"], calls[1]["session"]);
            assert_eq!(calls[1]["model"], MODEL);
            let fresh = chat::turn(&p.repo, None, None, None, None, false)?;
            assert_ne!(fresh["thread_id"], resumed["thread_id"]);
            assert_eq!(fresh["messages"], json!([]));
            assert_eq!(p.prompts()?.len(), 2);
            p.assert_no_project();
            Ok(Value::Null)
        },
    ])
}

#[test]
fn unconfirmed_pi_reply_is_not_published() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            let empty = chat::turn(&p.repo, None, None, None, None, false)?;
            let thread = string(&empty, "thread_id")?;
            rejected(
                p.message(Some(thread), Some(MODEL), "cut-before-settled"),
                &["Pi"],
            );
            Ok(empty)
        },
        |p, empty| {
            let resumed = p.history(string(&empty, "thread_id")?)?;
            let messages = resumed["messages"]
                .as_array()
                .context("missing original input")?;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["text"], "cut-before-settled");
            assert_eq!(p.prompts()?.len(), 1);

            p.assert_no_project();
            Ok(Value::Null)
        },
    ])
}

#[test]
fn ordinary_delegation_uses_a_separate_brief_and_returns_one_result() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            fs::copy(BRAINSTORM, p.repo.join("brainstorming.yaml"))?;
            fs::copy(DEVELOPMENT, p.repo.join("development.yaml"))?;

            let result = p.message(None, Some(MODEL), "delegate-only private-canary")?;
            let tasks = result["tasks"].as_array().context("missing delegate")?;
            assert_eq!(tasks.len(), 1);
            let task = &tasks[0];
            assert!(task["parent_id"].is_null());
            assert_eq!(task["source_thread"], result["thread_id"]);
            assert_ne!(task["thread_id"], result["thread_id"]);
            assert_eq!(task["status"], "completed", "{task}");
            assert_eq!(task["result"]["text"], "independent-result");

            Ok(result)
        },
        |p, result| {
            let resumed = p.history(string(&result, "thread_id")?)?;
            assert_eq!(resumed["tasks"], result["tasks"]);
            let prompts = p.prompts()?;
            assert_eq!(prompts.len(), 3, "{prompts:?}");
            assert_eq!(prompts[1]["message"], "check-only-the-brief");
            assert_ne!(prompts[1]["session"], prompts[0]["session"]);
            assert_eq!(prompts[2]["session"], prompts[0]["session"]);
            assert!(
                prompts[2]["message"]
                    .as_str()
                    .unwrap()
                    .contains("independent-result")
            );
            assert!(prompts.iter().all(|call| call["role"].is_null()));

            p.assert_no_project();
            Ok(Value::Null)
        },
    ])
}

#[test]
fn concurrent_chat_cancellation_reaps_only_the_owned_subtree() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            // Use the normal host budget. The Pi peers form a barrier at the prompt
            // boundary so serialized execution cannot produce a passing result.
            let result = p.message(None, Some(MODEL), "cancel-one-subtree")?;
            let tasks = result["tasks"].as_array().context("missing siblings")?;
            assert_eq!(tasks.len(), 2);
            let branch = tasks
                .iter()
                .find(|t| t["task"] == "cancel-branch")
                .context("missing cancelled branch")?;
            let sibling = tasks
                .iter()
                .find(|t| t["task"] == "keep-sibling")
                .context("missing survivor")?;
            assert_eq!(branch["status"], "cancelled");
            assert_eq!(branch["reason"], "scope changed");
            assert!(branch["result"].is_null());
            assert_eq!(sibling["status"], "completed");
            assert_eq!(sibling["result"]["text"], "surviving-result");
            assert_eq!(result["text"], "integrated surviving result");
            let calls = p.prompts()?;
            let evidence = calls
                .iter()
                .find(|c| c["overlap"].is_object())
                .context("no process barrier")?;
            let leaf = evidence["leaf"].as_str().context("missing grandchild")?;
            assert_eq!(branch["children"], json!([leaf]));
            let cancelled = evidence["cancelled"]
                .as_array()
                .context("missing cancellation receipt")?;
            assert_eq!(cancelled.len(), 2);
            assert!(cancelled.contains(&branch["task_id"]) && cancelled.contains(&json!(leaf)));

            for name in ["cancel-branch", "cancel-leaf", "keep-sibling"] {
                let pid = evidence["overlap"][name]
                    .as_i64()
                    .context("missing worker PID")?;
                // Signal zero only checks existence. After the turn returns, even the
                // cancelled processes must have been reaped, not left as zombies.
                assert_eq!(
                    unsafe { libc::kill(pid.try_into()?, 0) },
                    -1,
                    "{name} PID {pid}"
                );
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ESRCH)
                );
            }

            Ok(json!({
                "result": result, "leaf": leaf, "calls": calls.len(),
                "branch": branch["task_id"], "sibling": sibling["thread_id"]
            }))
        },
        |p, saved| {
            let result = &saved["result"];
            let thread = string(result, "thread_id")?;
            let leaf = string(&saved, "leaf")?;
            let reopened = p.history(thread)?;
            assert_eq!(reopened["tasks"], result["tasks"]);
            assert_eq!(reopened["messages"], result["messages"]);
            assert_eq!(p.prompts()?.len(), saved["calls"]);
            let inspected = p.message(Some(thread), None, &format!("inspect-leaf {leaf}"))?;
            let status: Value =
                serde_json::from_str(inspected["text"].as_str().context("missing leaf status")?)?;
            assert_eq!(status["task_id"], leaf);
            assert_eq!(status["parent_id"], saved["branch"]);
            assert_eq!(status["status"], "cancelled");
            assert!(status["result"].is_null());
            assert_eq!(inspected["tasks"], result["tasks"]);
            assert!(!inspected.to_string().contains("stale-"));
            let reports: Vec<_> = inspected["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "agent")
                .collect();
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0]["from"], saved["sibling"]);
            assert_eq!(reports[0]["text"], "surviving-result");

            p.assert_no_project();
            Ok(Value::Null)
        },
    ])
}

#[test]
fn ordinary_decision_survives_restart_and_suggestion_only_samples_the_answer() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            let pending = chat::turn(&p.repo, None, Some(MODEL), Some("ask-storage"), None, true)?;
            assert_eq!(pending["waiting"], true);
            Ok(pending)
        },
        |p, pending| {
            let thread = string(&pending, "thread_id")?;
            let reopened = p.history(thread)?;
            assert_eq!(reopened["decision"], pending["decision"]);
            assert_eq!(
                reopened["plan"],
                json!([{"step":"Choose storage","status":"in_progress"}])
            );
            assert_eq!(p.prompts()?.len(), 1);
            let input = json!({"request_id":reopened["request_id"],"answers":[{"header":"Storage","selected":["SQLite"]}]});

            let reply = chat::turn(&p.repo, Some(thread), None, None, Some(&input), true)?;
            assert_eq!(reply["text"], "first-reply");
            assert_eq!(reply["suggestion"], "What about backups?");
            Ok(json!({"thread_id":thread,"answer":input}))
        },
        |p, saved| {
            let thread = string(&saved, "thread_id")?;
            rejected(
                chat::turn(
                    &p.repo,
                    Some(thread),
                    None,
                    None,
                    Some(&saved["answer"]),
                    true,
                ),
                &["request"],
            );
            let history = p.history(thread)?;
            assert!(history["decision"].is_null());
            assert_eq!(history["tasks"], json!([]));
            assert!(
                !history["messages"]
                    .to_string()
                    .contains("What about backups?")
            );
            let calls = p.prompts()?;
            assert_eq!(calls.len(), 3);
            assert!(calls[1]["message"].as_str().unwrap().contains("SQLite"));
            assert!(calls[2]["sample"].is_string());
            assert!(
                calls[2]["transcript"]
                    .as_str()
                    .unwrap()
                    .contains("first-reply")
            );

            p.assert_no_project();
            Ok(Value::Null)
        },
    ])
}

#[test]
fn explicit_selection_is_scoped_to_the_workflow_and_preserves_the_source_thread() -> Result<()> {
    scenario(&[
        |p, _| {
            p.use_fake_pi()?;
            p.configure_tasks()?;
            fs::copy(BRAINSTORM, p.repo.join("brainstorming.yaml"))?;
            fs::copy(DEVELOPMENT, p.repo.join("development.yaml"))?;

            let first = p.message(None, None, "修个 bug violet-73")?;
            p.assert_no_project();
            rejected(
                chat::launch(
                    &p.repo,
                    string(&first, "thread_id")?,
                    "preserve my input",
                    &p.repo.join("missing.yaml"),
                ),
                &["missing.yaml"],
            );
            Ok(first)
        },
        |p, first| {
            let thread = string(&first, "thread_id")?;
            let history = p.history(thread)?;
            assert!(
                history["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "user" && m["text"] == "preserve my input")
            );

            let rt = Runtime::open(&p.repo)?;
            assert!(rt.store.read(|db| db.all(false))?.is_empty());
            let path = p.repo.join("brainstorming.yaml");
            let launched = chat::launch(&p.repo, thread, "compare login flows", &path)?;
            assert_eq!(launched["thread_id"], thread);
            assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
            let snapshot = config::load(&path)?;
            fs::remove_file(path)?;
            Ok(json!({
                "thread_id": thread, "task_id": string(&launched, "task_id")?, "snapshot": snapshot
            }))
        },
        |p, saved| {
            let thread = string(&saved, "thread_id")?;
            let rt = Runtime::open(&p.repo)?;
            let shown = rt.store.get(string(&saved, "task_id")?)?;
            assert_eq!(shown.data["agent_workflow"], saved["snapshot"]);
            assert_eq!(shown.data["workflow_source_thread"], thread);
            assert_eq!(shown.spec["objective"], "compare login flows");
            let next = p.message(Some(thread), None, "Return to our original question")?;
            assert_eq!(next["thread_id"], thread);
            assert_eq!(next["text"], "seen-violet");
            assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
            assert_eq!(p.prompts()?.len(), 2);
            Ok(Value::Null)
        },
    ])
}

#[test]
fn root_identity_includes_both_resolved_prompts_and_survives_restart() -> Result<()> {
    scenario(&[
        |p, _| {
            p.configure_tasks()?;
            let dir = p.repo.join("rules");
            fs::create_dir(&dir)?;
            let yaml = "name: login-fix
entry: developer
roles:
  developer:
    prompt: author.md
    hooks:
      after_agent:
        - {handler: sample, prompt: check.md}
        - {handler: run_checks}
        - {handler: 'agent:code_reviewer'}
  code_reviewer:
    prompt: Review the candidate independently.
";
            fs::write(dir.join("work.yaml"), yaml)?;
            fs::write(
                dir.join("author.md"),
                "Write code and consult @code_reviewer when needed.",
            )?;
            fs::write(dir.join("check.md"), "Check the original goal.")?;

            let path = dir.join("work.yaml");
            let snapshot = config::load(&path)?;
            p.assert_no_project();
            assert_eq!(snapshot["version"], 1);
            assert!(snapshot["digest"].as_str().is_some_and(|s| !s.is_empty()));
            let role = &snapshot["definition"]["roles"]["developer"];
            assert_eq!(
                role["prompt"],
                "Write code and consult @code_reviewer when needed."
            );
            assert_eq!(
                role["hooks"]["after_agent"][0]["prompt"],
                "Check the original goal."
            );
            fs::write(
                dir.join("work.json"),
                serde_json::to_vec(&snapshot["definition"])?,
            )?;

            assert_eq!(config::load(&dir.join("work.json"))?, snapshot);
            let first = Runtime::open(&p.repo)?.start_workflow(&path, "fix login", false)?;
            assert_eq!(first.data["agent_workflow"], snapshot);
            assert_eq!(first.data["agent_workflow_digest"], snapshot["digest"]);
            assert!(first.mode.is_development());
            Ok(json!({"id":first.id,"snapshot":snapshot}))
        },
        |p, saved| {
            let id = string(&saved, "id")?;
            let dir = p.repo.join("rules");
            let rt = Runtime::open(&p.repo)?;
            let add = |name: &str| rt.start_workflow(&dir.join(name), "fix login", false);
            assert_eq!(add("work.json")?.id, id);
            fs::write(dir.join("check.md"), "Require a regression test.")?;
            let changed = add("work.yaml")?;
            assert_ne!(changed.id, id);
            assert_ne!(
                changed.data["agent_workflow_digest"],
                saved["snapshot"]["digest"]
            );
            assert_ne!(
                changed.data["agent_workflow"]["digest"],
                saved["snapshot"]["digest"]
            );
            fs::write(dir.join("author.md"), "Implement and document the change.")?;
            let latest = add("work.yaml")?;
            assert_ne!(latest.id, changed.id);
            assert_eq!(
                latest.data["agent_workflow"]["definition"]["roles"]["developer"]["prompt"],
                "Implement and document the change."
            );
            fs::remove_dir_all(&dir)?;
            assert!(add("work.yaml").is_err());
            Ok(saved)
        },
        |p, saved| {
            let rt = Runtime::open(&p.repo)?;
            let task = rt.store.get(string(&saved, "id")?)?;
            assert_eq!(task.data["agent_workflow"], saved["snapshot"]);
            assert_eq!(decision::pending(&rt, &task)?, Value::Null);
            rejected(
                decision::answer(&rt, &task, "unknown", &json!([])),
                &["Unknown or expired decision request"],
            );
            assert_eq!(rt.store.read(|db| db.all(false))?.len(), 3);
            Ok(Value::Null)
        },
    ])
}

#[test]
fn scheduler_uses_frozen_host_and_parks_until_one_valid_decision() -> Result<()> {
    scenario(&[
        |p, _| {
            p.configure_tasks()?;
            p.use_fake_pi()?;
            let path = p.repo.join("rules.yaml");
            fs::copy(BRAINSTORM, &path)?;

            let task = Runtime::open(&p.repo)?.start_workflow(&path, "choose storage", false)?;
            fs::remove_file(path)?;
            Ok(json!({
                "id": task.id, "prompt": task.workflow_definition()?["roles"]["host"]["prompt"]
            }))
        },
        |p, saved| {
            let rt = Runtime::open(&p.repo)?;
            let id = string(&saved, "id")?;
            let tick = rt.run_local_once()?.context("missing scheduler result")?;
            assert_eq!(tick["progressed"], true, "{tick}");
            let shown = rt.store.get(id)?;
            assert_eq!(
                shown.phase,
                "waiting",
                "first tick {tick}, recent events {:?}",
                rt.store.read(|db| db.events(Some(id), 8, None, None))?
            );
            let calls = p.prompts()?;
            assert_eq!(calls[0]["role"], "host");
            assert_eq!(calls[0]["instructions"], saved["prompt"]);
            let pool = calls[1]["capabilities"]["roles"]
                .as_array()
                .context("missing role pool")?;
            assert_eq!(pool.len(), 10);
            assert!(pool.iter().all(|role| role.get("prompt").is_none()));
            assert!(
                pool.iter()
                    .any(|r| r["id"] == "critic" && r["description"].is_string())
            );

            Ok(saved)
        },
        |p, saved| {
            let rt = Runtime::open(&p.repo)?;
            let task = rt.store.get(string(&saved, "id")?)?;
            let question = decision::pending(&rt, &task)?;
            let status = rt.workflow_status(&task.id)?;
            assert_eq!(status["pending"], question);
            assert_eq!(status["can_advance"], false);
            let request = string(&question, "request_id")?;
            let answer = json!([{"header":"Storage","selected":["SQLite"]}]);
            let receipt = decision::answer(&rt, &task, request, &answer)?;
            assert_eq!(receipt["waiting"], false);
            Ok(json!({"id":task.id,"question":question,"answer":answer,"receipt":receipt}))
        },
        |p, saved| {
            let rt = Runtime::open(&p.repo)?;
            let task = rt.store.get(string(&saved, "id")?)?;
            let request = string(&saved["question"], "request_id")?;
            let receipt = decision::answer(&rt, &task, request, &saved["answer"])?;
            assert_eq!(receipt, saved["receipt"]);
            let resumed = rt.store.get(&task.id)?;
            assert!(decision::pending(&rt, &resumed)?.is_null());
            let status = rt.workflow_status(&resumed.id)?;
            assert!(status["pending"].is_null());
            assert_eq!(status["can_advance"], true, "{status}");
            assert_eq!(resumed.phase, saved["question"]["phase"]);
            assert_eq!(resumed.data["decisions"], json!([receipt]));
            Ok(Value::Null)
        },
    ])
}

#[test]
fn missing_bound_snapshot_blocks_before_pi_and_rejects_recovery() -> Result<()> {
    scenario(&[
        |p, _| {
            p.configure_tasks()?;
            let rt = Runtime::open(&p.repo)?;
            let path = Path::new(BRAINSTORM);
            let old = rt.start_workflow(path, "historical discussion", false)?;
            let task = rt.start_workflow(path, "compare designs", false)?;
            // Only the damaged binding has a digest. The unbound row must stay read-only.
            ensure!(rt.store.path.canonicalize()?.starts_with(&p.home));
            let db = rusqlite::Connection::open(&rt.store.path)?;
            let unbind = "UPDATE tasks SET data=json_remove(data,'$.agent_workflow',
                          '$.agent_workflow_digest') WHERE id=?";
            assert_eq!(db.execute(unbind, [&old.id])?, 1);
            assert_eq!(
                db.execute(
                    "UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?",
                    [&task.id],
                )?,
                1
            );
            Ok(json!({"id":task.id,"old":rt.store.get(&old.id)?}))
        },
        |p, saved| {
            let id = string(&saved, "id")?;
            let rt = Runtime::open(&p.repo)?;
            rt.run_local_once()?;
            let old = string(&saved["old"], "id")?;
            rejected(rt.recovery_check(old), &[old, "agent_workflow"]);
            assert_eq!(json!(rt.store.get(old)?), saved["old"]);

            let blocked = rt.store.get(id)?;
            assert_eq!(blocked.phase, "blocked");
            assert_eq!(blocked.data["block"]["reason"], "workflow_recovery");
            assert!(blocked.data["agent_workflow_digest"].is_string());
            assert!(blocked.data.get("agent_workflow").is_none());
            let history = rt.store.read(|db| db.events(Some(id), 100, None, None))?;
            assert!(
                history
                    .iter()
                    .any(|event| event["kind"] == "workflow_recovery"),
                "{history:?}"
            );
            rejected(rt.recovery_check(id), &[id, "agent_workflow"]);
            assert_eq!(rt.store.get(id)?, blocked);
            Ok(Value::Null)
        },
    ])
}

#[test]
fn bad_references_and_missing_review_fail_before_admission() -> Result<()> {
    scenario(&[|p, _| {
        p.configure_tasks()?;
        let file = p.repo.join("brainstorming.yaml");
        let rt = Runtime::open(&p.repo)?;
        let add = || rt.start_workflow(&file, "check onboarding", false);
        rejected(add(), &["brainstorming.yaml"]);
        let mut definition = config::load(Path::new(BRAINSTORM))?["definition"].take();
        definition["roles"]["critic"]["name"] = json!("Different display name");
        definition["roles"]["host"]["prompt"] = json!(
            "Ask @critic about /update_plan. Keep `@example`, /tmp/a, https://example.org and user@example.org."
        );
        fs::write(&file, serde_json::to_vec(&definition)?)?;
        config::load(&file)?;
        let critic = definition["roles"]
            .as_object_mut()
            .unwrap()
            .remove("critic")
            .unwrap();
        fs::write(&file, serde_json::to_vec(&definition)?)?;
        rejected(add(), &["roles.host.prompt", "@critic"]);
        definition["roles"]["critic"] = critic;
        definition["roles"]["host"]["hooks"]["after_agent"][0]["async"] = json!(true);
        fs::write(&file, serde_json::to_vec(&definition)?)?;
        rejected(add(), &["after_agent"]);
        assert!(rt.store.read(|db| db.all(false))?.is_empty());

        fs::copy(BRAINSTORM, &file)?;
        let admitted = add()?;
        assert_eq!(admitted.data["agent_workflow"], config::load(&file)?);
        fs::remove_file(&file)?;
        rejected(add(), &["brainstorming.yaml"]);
        assert_eq!(rt.store.read(|db| db.all(false))?, vec![admitted]);
        Ok(Value::Null)
    }])
}
