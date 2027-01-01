//! Fixed local notification for asynchronous workflow Hooks.
use super::{Result, Runtime, Value, digest, ensure, json};
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Only this reviewed program may run. The path is never reopened by Bash.
pub const SCRIPT: &str = "builtin printf '%s %s\\n' \"$1\" \"$2\"\n";
/// Validate the local label during declaration parsing and again at dispatch.
pub fn valid_target(target: &str) -> bool {
    target == "local"
}

fn id(rt: &Runtime, key: &str) -> String {
    digest(&json!([rt.project_id, rt.root, key]))
}

fn record(rt: &Runtime, key: &str) -> String {
    format!("workflow:external:receipt:{}", id(rt, key))
}

pub fn audit(rt: &Runtime, key: &str) -> Result<Value> {
    rt.store.meta(&record(rt, key))
}

pub fn notification_path(rt: &Runtime, key: &str) -> PathBuf {
    rt.store
        .directory
        .join(format!("notification-{}.txt", id(rt, key)))
}

/// Only the checked Hook dispatcher supplies a stable occurrence/action key and event.
/// A committed reservation is never reclaimed, including after a crash.
pub(super) fn dispatch(
    boundary: &super::Boundary<'_>,
    definition: &Value,
    call: &super::Call<'_>,
) -> Result<super::Reply> {
    let event = boundary.event;
    ensure!(
        crate::workflow::semantics::catalog()?
            .get("notify_local")
            .and_then(|tool| tool.action)
            == Some(crate::workflow::semantics::Action::NotifyLocal),
        "Local notification is unavailable"
    );
    let role = &definition["roles"][event.role];
    let owner = if matches!(event.event, "before_workflow" | "after_workflow") {
        definition
    } else {
        role
    };
    ensure!(
        call.asynchronous
            && !super::roles::uses_native_search(role)
            && owner["hooks"][event.event].get(call.index) == Some(call.declaration)
            && event.tool == call.declaration["tool"].as_str(),
        "Notification unavailable for this assignment"
    );
    crate::workflow::config::hook(
        call.declaration,
        "notification",
        event.event,
        definition["roles"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Missing roles"))?,
    )?;
    let (mut receipt, launch) = reserve(
        boundary.rt,
        &call.key,
        super::string(call.declaration, "recipient")?,
        event.event,
        |db| {
            boundary.current(db)?;
            let limit = boundary.rt.settings.max_tool_calls as u64;
            if event.tool.is_some() && limit > 0 {
                let attempts = boundary.context["tool_attempts"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| anyhow::anyhow!("Missing host tool attempt counter"))?;
                let actions:u64 = db.scalar(
                    "SELECT count(*) FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
                     AND data->>'session_id'=?4 AND ((kind='workflow_thread_tool' AND data->>'hook_key' IS NOT NULL)
                     OR kind='workflow_hook_tool_reserved')",
                    rusqlite::params![boundary.task.id,boundary.task.revision,boundary.run,super::string(boundary.context,"session_id")?],
                )?;
                ensure!(
                    attempts.saturating_add(actions) < limit,
                    "Session tool budget exhausted"
                );
            }
            db.event(
                "workflow_hook_tool_reserved",
                json!({
                    "session_id":boundary.context["session_id"], "hook_key":call.key,
                    "handler":call.handler,"event":event.event,"tool":event.tool,
                    "notification":id(boundary.rt,&call.key)
                }),
                Some(boundary.task),
                (!boundary.run.is_empty()).then_some(boundary.run),
            )?;
            Ok(())
        },
    )?;
    if !launch {
        return Ok(super::Reply::Registered);
    }
    let mut worker = boundary.rt.research_runtime();
    worker.stop = boundary.rt.stop.clone();
    let task = boundary.task.clone();
    let run_id = boundary.run.to_owned();
    let ended = event.event == "after_workflow" || task.terminal() || task.phase == "blocked";
    let key = call.key.clone();
    let queued = receipt.clone();
    if std::thread::Builder::new().name("local-notification".into()).spawn(move || {
        let live = |db: &super::Db<'_>| -> Result<bool> {
            let now = db.get(&task.id)?;
            Ok(now.revision == task.revision && now.generation == task.generation && now.phase == task.phase && super::super::same_binding(&now,&task) && now.data["work_version"] == task.data["work_version"] && (ended || db.run_is_current(&task,&run_id)?))
        };
        if finish(&worker,&key,queued,live).is_err() {
            let _ = worker.store.event("workflow_hook_error",json!({"notification":id(&worker,&key),"error":"Failed to persist local notification result"}),Some(&task),None);
        }
    }).is_err() {
        receipt["state"] = json!("failed");
        boundary.rt.store.set_meta(&record(boundary.rt,&call.key),&receipt)?;
        anyhow::bail!("Cannot start local notification worker");
    }
    Ok(super::Reply::Queued(receipt))
}

fn reserve(
    rt: &Runtime,
    key: &str,
    target: &str,
    event: &str,
    current: impl FnOnce(&super::Db<'_>) -> Result<()>,
) -> Result<(Value, bool)> {
    let name = record(rt, key);
    let valid = !key.is_empty()
        && valid_target(target)
        && matches!(
            event,
            "before_workflow"
                | "after_workflow"
                | "before_agent"
                | "after_agent"
                | "before_tool"
                | "after_tool"
        );
    let (receipt, launch) = rt.store.write(|db| {
        let previous = db.meta(&name)?;
        if !previous.is_null() {
            ensure!(
                valid
                    && previous["id"] == id(rt, key)
                    && previous["target"] == target
                    && previous["event"] == event
                    && previous["sha256"]
                        == crate::workflow::semantics::local_notification().script_sha256,
                "Notification key conflict"
            );
            return Ok((previous, false));
        }
        ensure!(valid, "Invalid local notification");
        current(db)?;
        let receipt = json!({
            "state":"reserved", "at":chrono::Utc::now().timestamp(), "id":id(rt,key),
            "target":target, "event":event,
            "sha256":crate::workflow::semantics::local_notification().script_sha256
        });
        db.set_meta(&name, &receipt)?;
        Ok((receipt, true))
    })?;
    ensure!(
        launch || receipt["state"] == "delivered",
        "Local notification unavailable ({})",
        receipt["state"]
    );
    Ok((receipt, launch))
}

fn finish(
    rt: &Runtime,
    key: &str,
    mut receipt: Value,
    live: impl FnOnce(&super::Db<'_>) -> Result<bool>,
) -> Result<Value> {
    let name = record(rt, key);
    // Serialize the final task check and spawn with project stop. Wait outside the lock.
    let mut process = None;
    let transaction = rt.store.write(|db| {
        ensure!(
            receipt["state"] == "reserved" && db.meta(&name)? == receipt,
            "Lost notification reservation"
        );
        if rt.stop.load(std::sync::atomic::Ordering::Acquire) || !live(db)? {
            return Ok("cancelled");
        }
        match spawn(
            &notification_path(rt, key),
            super::string(&receipt, "target")?,
            super::string(&receipt, "event")?,
        ) {
            Ok(child) => {
                process = Some(child);
                receipt["started"] = json!(true);
                db.set_meta(&name, &receipt)?;
                Ok("reserved")
            }
            Err(_) => Ok("failed"),
        }
    });
    let status = match process {
        Some((mut child, _cwd)) => {
            if transaction.is_err() || rt.stop.load(std::sync::atomic::Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                transaction?;
                "cancelled"
            } else {
                wait(rt, child).unwrap_or("failed")
            }
        }
        None => transaction?,
    };
    receipt["state"] = json!(status);
    rt.store.set_meta(&name, &receipt)?;
    Ok(receipt)
}

fn spawn(
    path: &Path,
    target: &str,
    event: &str,
) -> Result<(std::process::Child, tempfile::TempDir)> {
    let cwd = tempfile::tempdir()?;
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let child = Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-s", "--", target, event])
        .current_dir(cwd.path())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()?;
    Ok((child, cwd))
}

fn wait(rt: &Runtime, mut child: std::process::Child) -> Result<&'static str> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = (|| -> Result<_> {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(SCRIPT.as_bytes())?;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(if status.success() {
                    "delivered"
                } else {
                    "failed"
                });
            }
            if rt.stop.load(std::sync::atomic::Ordering::Acquire) {
                return Ok("cancelled");
            }
            if Instant::now() >= deadline {
                return Ok("timeout");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if !matches!(result, Ok("delivered" | "failed")) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::local_runtime;
    use std::fs;

    fn dispatch(rt: &Runtime, key: &str, target: &str, event: &str) -> Result<Value> {
        let (receipt, launch) = reserve(rt, key, target, event, |_| Ok(()))?;
        let result = if launch {
            finish(rt, key, receipt, |_| Ok(true))?
        } else {
            receipt
        };
        ensure!(result["state"] == "delivered", "Not delivered");
        Ok(result)
    }

    fn runtime(root: &Path) -> Result<Runtime> {
        local_runtime(
            root,
            "[pi]\nmodel='fixture/test'\n[checks.unit]\nargv=['true']\n",
        )
    }

    #[test]
    fn frozen_notification_runs_once_through_hook() -> Result<()> {
        use crate::workflow::config;
        let dir = tempfile::tempdir()?;
        let mut rt = runtime(dir.path())?;
        rt.settings.max_tool_calls = 2;
        let mut rule =
            json!({"tool":"read","handler":"tool:notify_local","async":true,"recipient":"local"});
        for field in ["command", "path", "message", "forward_result", "url"] {
            rule[field] = json!("unsafe");
            assert!(config::hook(&rule, "rule", "after_tool", &Default::default()).is_err());
            rule.as_object_mut().unwrap().remove(field);
        }
        let path = rt.root.join("workflow.json");
        let definition = json!({"name":"local","entry":"developer","roles":{
            "developer":{"prompt":"Work","hooks":{"after_tool":[rule],"after_agent":[
                {"handler":"run_checks"},{"handler":"agent:peer"}
            ]}},"peer":{"prompt":"Review"}
        }});
        fs::write(&path, definition.to_string())?;
        let snapshot = config::load(&path)?;
        let (task, run) = rt.store.write(|db| {
            let task = db.add_local(
                &crate::settings::spec_from_text("Test notification")?,
                json!({"agent_workflow":snapshot}),
            )?;
            let task =
                db.test_transition(&task, "implement", "planned", Value::Null, Value::Null)?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let emit = |call| {
            super::super::agent(
                &rt,
                &task,
                &run,
                "implement",
                &json!({"session_id":"fixture","tool_attempts":1,"tool":"read","tool_call_id":call,"tool_result":{"isError":false}}),
                "after_tool",
                &rt.root.join("fixture.jsonl"),
                &rt.root,
                "fixture/test",
            )
        };
        emit("first")?;
        emit("first")?;
        let exhausted = emit("another").unwrap_err();
        assert!(format!("{exhausted:#}").contains("Session tool budget exhausted"));
        let reservations = rt
            .store
            .task_events(&task, "workflow_hook_tool_reserved", 10)?;
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0]["data"]["session_id"], "fixture");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state:String = rt.store.read(|db|Ok(db.scalar("SELECT json_extract(value,'$.state') FROM metadata WHERE key LIKE 'workflow:external:receipt:%'",[]) ?))?;
            if state != "reserved" {
                assert_eq!(state, "delivered");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let key = reservations[0]["data"]["hook_key"].as_str().unwrap();
        let completed = audit(&rt, key)?;
        assert_eq!(completed["id"], reservations[0]["data"]["notification"]);
        assert_eq!(
            fs::read_to_string(notification_path(&rt, key))?,
            "local after_tool\n"
        );
        assert_eq!(dispatch(&rt, key, "local", "after_tool")?, completed);
        let copied = record(&rt, "different-key");
        rt.store.set_meta(&copied, &completed)?;
        assert!(dispatch(&rt, "different-key", "local", "after_tool").is_err());
        rt.stop.store(true, std::sync::atomic::Ordering::Release);
        assert!(dispatch(&rt, "stopped", "local", "after_tool").is_err());
        assert_eq!(audit(&rt, "stopped")?["state"], "cancelled");
        Ok(())
    }

    #[test]
    fn failed_output_and_uncertain_reservations_never_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = runtime(dir.path())?;
        let output = notification_path(&rt, "failed");
        fs::write(&output, "preserved")?;
        assert!(dispatch(&rt, "failed", "local", "after_tool").is_err());
        assert_eq!(audit(&rt, "failed")?["state"], "failed");
        assert_eq!(fs::read_to_string(&output)?, "preserved");
        fs::remove_file(&output)?;
        reserve(&rt, "interrupted", "local", "after_tool", |_| Ok(()))?;
        drop(rt);
        let rt = runtime(dir.path())?;
        for key in ["failed", "interrupted"] {
            assert!(dispatch(&rt, key, "local", "after_tool").is_err());
            assert!(!notification_path(&rt, key).exists());
        }
        Ok(())
    }
}
