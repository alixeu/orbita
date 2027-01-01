use super::*;
use crate::{store::TaskMode, test_support::local_runtime, workflow::lifecycle};
use tempfile::tempdir;

const BASE: &str = "name: brainstorming
entry: host
roles:
  host:
    prompt: Compare directions.
    hooks:
      after_agent:
        - handler: agent:reviewer
  critic:
    prompt: Find counterexamples.
  reviewer:
    prompt: Check the evidence.
";

fn start(rt: &Runtime, path: &Path) -> Result<Task> {
    let snapshot = config::load(path)?;
    rt.store.write(|db| {
        let mode = TaskMode::Brainstorming;
        db.add_local_mode(
            &mode.spec_from_text("When should users register?")?,
            json!({"agent_workflow":snapshot}),
            mode,
        )
    })
}

fn candidate(rt: &Runtime, task: &Task) -> Result<()> {
    // The native synchronous reviewer records the handoff without starting Pi.
    let run = rt.store.write(|db| db.start(task))?;
    lifecycle::agent(
        rt,
        task,
        &run,
        "brainstorm_overall",
        &json!({"candidate":"Describe guest recovery.","session_id":"host-1"}),
        "after_agent",
        &rt.root.join("host-1.jsonl"),
        &rt.root,
        "fixture/test",
    )
}

#[test]
fn replay_verifies_the_staged_delegation_for_both_definitions() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("next.yaml");
    let text = BASE.replace(
        "      after_agent:",
        r#"      after_tool:
        - handler: github_sync
          tool: delegate_task
          target: reviewer
          matcher:
            mode: all
            conditions:
              - {field: receipt.status, op: equals, value: staged}
              - {field: receipt.should_yield, op: equals, value: true}
              - {field: receipt.recorded, op: equals, value: false}
      after_agent:"#,
    );
    fs::write(&path, &text)?;
    let task = start(&rt, &path)?;
    let file = crate::pi::sessions::new_path(&rt.store)?;
    let run = rt.store.write(|db| {
        let run = db.start(&task)?;
        db.event(
            "pi_session",
            json!({"session_id":"host-1","session_file":file,
            "phase":"brainstorm_overall","workflow_role":"host"}),
            Some(&task),
            Some(&run),
        )?;
        Ok(run)
    })?;
    let args = json!({"role":"reviewer","task":"private brief"});
    let node = format!("n_{}", crate::id());
    let details = json!({"dispatch":true,"operation":{"name":"delegate_task","args":args,
        "delegation":{"task_id":node,"thread_id":node,"mode":"wait"}}});
    let header = json!({"type":"session","id":"host-1","cwd":rt.root});
    let call = json!({"type":"message","message":{"role":"assistant","content":[
        {"type":"toolCall","id":"call_1","name":"delegate_task","arguments":args}]}});
    let result = json!({"type":"message","message":{"role":"toolResult","toolCallId":"call_1",
        "toolName":"delegate_task","isError":false,"details":details,"content":[{"type":"text","text":"private result"}]}});
    let transcript = format!("{header}\n{call}\n{result}\n");
    fs::write(&file, &transcript)?;
    // Pi records the compact reservation. The host binds its call ID after acceptance.
    let mut live = json!({"session_id":"host-1","tool":"delegate_task","tool_call_id":"call_1",
        "tool_args":args,"tool_result":{"details":details}});
    live["tool_result"]["details"]["operation"]["call_id"] = json!("call_1");
    lifecycle::agent(
        &rt,
        &task,
        &run,
        "brainstorm_overall",
        &live,
        "after_tool",
        &file,
        &rt.root,
        "fixture/test",
    )?;
    let events = || rt.store.read(|db| db.events(None, -1, None, None));
    let saved = events()?;
    let compare = |proposal: &Path| improve(&rt, &task, &path, proposal, None, false);
    let report = compare(&path)?;
    assert_eq!(report["source"]["data"]["receipt"]["matched"], true);
    assert_eq!(report["replay"]["before"]["matched"], true);
    assert_eq!(report["replay"]["changed"], false);
    assert!(!report.to_string().contains("private "));
    fs::write(&proposal, text.replace("value: true", "value: false"))?;
    let changed = compare(&proposal)?;
    assert_eq!(changed["replay"]["after"]["matched"], false);
    assert_eq!(changed["replay"]["changed"], true);
    // Mandatory waiting changes the receipt, never the caller's omitted mode.
    let mode = text
        .replace("receipt.status", "receipt.mode")
        .replace("value: staged", "value: wait");
    fs::write(&proposal, &mode)?;
    assert_eq!(compare(&proposal)?["replay"]["after"]["matched"], true);
    fs::write(&proposal, mode.replace("receipt.mode", "input.mode"))?;
    assert_eq!(compare(&proposal)?["replay"]["after"]["matched"], false);
    assert_eq!(events()?, saved);
    assert_eq!(read(&file)?, transcript);
    for invalid in [
        transcript.replace("wait", "async"),
        transcript.replace("host-1", "another-session"),
        transcript.replace("call_1", "another-call"),
        format!("{header}\n{call}\n"),
    ] {
        fs::write(&file, invalid)?;
        assert!(compare(&path).is_err());
    }
    let cwd = text
        .replace("receipt.status", "context.cwd")
        .replace("value: staged", &format!("value: {}", json!(rt.root)));
    fs::write(&proposal, cwd)?;
    fs::write(&file, &transcript)?;
    assert_eq!(compare(&proposal)?["replay"]["after"]["matched"], true);
    let forged = crate::patch(&header, json!({"cwd":"/another/project"}));
    fs::write(&file, format!("{forged}\n{call}\n{result}\n"))?;
    assert!(compare(&proposal).is_err());

    // Older hosts pinned the arguments and receipt alone.
    let data = &report["source"]["data"];
    let id = crate::settings::digest(&json!([
        data["source"],
        data["version"],
        "host",
        "after_tool"
    ]));
    let legacy = hooks::matcher::evidence("delegate_task", "after_tool", "succeeded", &live)?;
    rt.store
        .set_meta(&format!("workflow:hook-evidence:{id}"), &json!(legacy))?;
    fs::write(&file, &transcript)?;
    assert_eq!(compare(&path)?["replay"]["before"]["matched"], true);
    assert!(compare(&proposal).is_err());
    Ok(())
}

#[test]
fn replay_reopens_original_read_receipts_without_expanding_their_scope() -> Result<()> {
    for (tool, args, receipt, extra, field, value) in [
        (
            "thread_read",
            json!({"thread_id":"parent","view":"messages"}),
            json!({"version":7}),
            json!({"thread_id":"host-1","view":"messages","offset":0,"total":1}),
            "version",
            "7",
        ),
        (
            "thread_list",
            json!({}),
            json!({"total":1}),
            json!({"offset":0}),
            "total",
            "1",
        ),
        (
            "task_status",
            json!({"task_id":"task-1"}),
            json!({"task_id":"task-1"}),
            json!({"role":"host","status":"running"}),
            "task_id",
            "task-1",
        ),
    ] {
        let dir = tempdir()?;
        let open = || local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n");
        let rt = open()?;
        let path = dir.path().join("current.yaml");
        let proposal = dir.path().join("next.yaml");
        let definition = |key: &str, expected: &str| {
            BASE.replace(
                "      after_agent:",
                &format!(
                    r#"      after_tool:
        - handler: github_sync
          tool: {tool}
          matcher:
            mode: all
            conditions:
              - {{field: receipt.{key}, op: equals, value: {expected}}}
              - {{field: context.cwd, op: equals, value: /project}}
      after_agent:"#
                ),
            )
        };
        fs::write(&path, definition(field, value))?;
        let task = start(&rt, &path)?;
        let file = crate::pi::sessions::new_path(&rt.store)?;
        let header = json!({"type":"session","id":"host-1","cwd":"/project"});
        let call = json!({"type":"message","message":{"role":"assistant","content":[{"type":"toolCall","id":"read","name":tool,"arguments":args}]}});
        let result = json!({"type":"message","message":{"role":"toolResult","toolCallId":"read","toolName":tool,"isError":false,"details":{"workflow":{"name":tool,"call_id":"read","result":crate::patch(&receipt,extra.clone())}}}});
        let transcript = format!("{header}\n{call}\n{result}\n");
        fs::write(&file, &transcript)?;
        // a0881ae8 pinned only the original public columns, including numeric versions.
        let inner = hooks::matcher::evidence_from_receipt(
            tool,
            "succeeded",
            &json!({"tool_args":args}),
            &receipt,
        );
        let pin = hooks::matcher::evidence_with_cwd(&inner, Some("/project"));
        rt.store.write(|db| {
            let run = db.start(&task)?;
            let launch =
                json!({"phase":"brainstorm_overall","session_id":"host-1","workflow_role":"host"});
            db.event(
                "pi_session",
                crate::patch(&launch, json!({"session_file":file})),
                Some(&task),
                Some(&run),
            )?;
            db.event(
                "workflow_hook",
                crate::patch(
                    &launch,
                    json!({"source":"source","version":"v1",
                "event":"after_tool","tool":tool,"tool_call_id":"read","status":"succeeded"}),
                ),
                Some(&task),
                Some(&run),
            )?;
            let id = crate::settings::digest(&json!(["source", "v1", "host", "after_tool"]));
            db.set_meta(&format!("workflow:hook-evidence:{id}"), &json!(pin))
        })?;
        drop(rt);
        let rt = open()?;
        let compare = |proposal: &Path| improve(&rt, &task, &path, proposal, None, false);
        assert_eq!(compare(&path)?["replay"]["before"]["matched"], true);
        for (key, expected) in extra.as_object().unwrap() {
            fs::write(&proposal, definition(key, &expected.to_string()))?;
            assert!(compare(&proposal).is_err());
        }
        fs::write(&file, transcript.replace("/project", "/elsewhere"))?;
        assert!(compare(&path).is_err());
        let mut changed = result;
        changed["message"]["details"]["workflow"]["result"][field] = Value::Null;
        fs::write(&file, format!("{header}\n{call}\n{changed}\n"))?;
        assert!(compare(&path).is_err());
    }
    Ok(())
}

#[test]
fn replay_respects_the_original_compact_delegation_projection() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("next.yaml");
    let text = BASE.replace(
        "      after_agent:",
        r#"      after_tool:
        - handler: github_sync
          tool: delegate_task
          matcher:
            mode: all
            conditions:
              - {field: receipt.status, op: equals, value: staged}
      after_agent:"#,
    );
    fs::write(&path, &text)?;
    let task = start(&rt, &path)?;
    let file = crate::pi::sessions::new_path(&rt.store)?;
    let transcript = r#"{"type":"session","id":"host-1","cwd":"/project"}
{"type":"message","message":{"role":"assistant","content":[{"type":"toolCall","id":"assign","name":"delegate_task","arguments":{"role":"reviewer","task":"Check","mode":"wait"}}]}}
{"type":"message","message":{"role":"toolResult","toolCallId":"assign","toolName":"delegate_task","isError":false,"details":{"dispatch":true,"operation":{"name":"delegate_task","args":{"role":"reviewer","task":"Check","mode":"wait"},"delegation":{"task_id":"n_0123456789abcdef0123456789abcdef","thread_id":"n_0123456789abcdef0123456789abcdef","mode":"wait"}}}}}
"#;
    fs::write(&file, transcript)?;
    rt.store.write(|db| {
        let run = db.start(&task)?;
        let launch = json!({"phase":"brainstorm_overall","session_id":"host-1","workflow_role":"host"});
        db.event("pi_session", crate::patch(&launch,json!({"session_file":file})), Some(&task), Some(&run))?;
        db.event("workflow_hook", crate::patch(&launch,json!({"source":"source","version":"v1",
            "event":"after_tool","tool":"delegate_task","tool_call_id":"assign","status":"succeeded","target":"reviewer"})), Some(&task), Some(&run))?;
        // 8de8fd07 projected only mode, status and the two IDs for this reservation.
        let id = crate::settings::digest(&json!(["source","v1","host","after_tool"]));
        db.set_meta(&format!("workflow:hook-evidence:{id}"), &json!("74d21e5769ab9d277a9a61b79d0dc35d8b53be1190e9e2e64c0fe6fbf9eb1e0b"))
    })?;
    let compare = |proposal: &Path| improve(&rt, &task, &path, proposal, None, false);
    assert_eq!(compare(&path)?["replay"]["before"]["matched"], true);
    for (field, value) in [
        ("receipt.recorded", "false"),
        ("receipt.should_yield", "true"),
        ("context.cwd", "/project"),
    ] {
        fs::write(
            &proposal,
            text.replace("receipt.status", field)
                .replace("value: staged", &format!("value: {value}")),
        )?;
        assert!(compare(&proposal).is_err());
    }
    fs::write(&file, transcript.replace("wait", "async"))?;
    assert!(compare(&path).is_err());
    Ok(())
}

#[test]
fn replay_only_uses_the_recorded_delegation_target() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let mut data = json!({"workflow_role":"lead","tool":"delegate_task","event":"after_tool","status":"succeeded"});
    let original = json!({"roles":{"lead":{},"peer":{}}});
    let mut next = original.clone();
    next["roles"]["lead"]["hooks"] =
        json!({"after_tool":[{"handler":"github_sync","tool":"delegate_task","target":"peer"}]});
    let compare = |data: &Value| replay(&rt, &json!({"data":data}), &original, &next);
    assert_eq!(compare(&data)?["after"]["matched"], false);
    data["target"] = json!("peer");
    assert_eq!(compare(&data)?["after"]["matched"], true);
    Ok(())
}

#[test]
fn failed_tool_replay_keeps_tool_filter_and_notification_only_rule() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let data = json!({"workflow_role":"plan","role":"task_planner","tool":"update_plan",
        "event":"after_tool","status":"failed"});
    let original = json!({"roles":{"plan":{"prompt":"Plan."}}});
    let mut next = original.clone();
    next["roles"]["plan"]["hooks"] = json!({"after_tool":[
        {"tool":"update_plan","handler":"sample","prompt":"Check."},
        {"tool":"thread_read","handler":"github_sync"},
        {"tool":"update_plan","handler":"github_sync","async":true}
    ]});
    let report = replay(&rt, &json!({"data":data}), &original, &next)?;
    let steps = &report["after"]["steps"];
    assert_eq!(steps[0]["matched"], false);
    assert_eq!(steps[1]["matched"], false);
    assert_eq!(steps[2]["order"], 1);
    assert_eq!(steps[2]["wait"], false);
    let mut changes = Vec::new();
    diff("", &original, &next, &mut changes);
    assert!(changes.contains(
        &json!({"path":"roles.plan.hooks.after_tool[2].async","before":null,"after":true})
    ));
    Ok(())
}

#[test]
fn commit_rechecks_file_bytes_and_expanded_sample_prompts() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("next.yaml");
    let prompt = dir.path().join("check.md");
    let text = BASE.replace(
        "- handler: agent:reviewer",
        "- handler: sample\n          prompt: check.md\n        - handler: agent:reviewer",
    );
    fs::write(&path, BASE)?;
    fs::write(&proposal, &text)?;
    fs::write(&prompt, "Check guest recovery.")?;
    let current = config::load(&path)?;
    let next = config::load(&proposal)?;
    let save = || commit(&path, BASE, &current, &proposal, &text, &next);
    fs::write(&prompt, "Changed after comparison.")?;
    assert!(save().is_err());
    assert_eq!(read(&path)?, BASE);
    fs::write(&prompt, "Check guest recovery.")?;
    let edited = format!("# Keep this comment\n{BASE}");
    fs::write(&path, &edited)?;
    assert!(save().is_err());
    assert_eq!(read(&path)?, edited);
    fs::write(&path, BASE)?;
    save()?;
    assert_eq!(read(&path)?, text);
    assert_eq!(config::load(&path)?, next);
    assert_eq!(fs::read_dir(dir.path())?.count(), 3);
    Ok(())
}

#[test]
fn preview_and_adoption_preserve_the_original_candidate_and_receipt() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("next.yaml");
    fs::write(&path, BASE)?;
    let task = start(&rt, &path)?;
    candidate(&rt, &task)?;
    let history = || rt.store.read(|db| db.events(None, -1, None, None));
    let events = history()?;
    let advice = BASE.replace(
        "Compare directions.",
        "Compare directions. Ask @critic for counterexamples.",
    );
    fs::write(&proposal, &advice)?;
    let report = improve(&rt, &task, &path, &proposal, None, false)?;
    assert_eq!(report["applied"], false);
    assert_eq!(report["source"]["data"]["session_id"], "host-1");
    assert_eq!(report["source"]["data"]["receipt"]["state"], "waiting");
    assert_eq!(
        report["changes"],
        json!([{"path":"roles.host.prompt","before":"Compare directions.","after":"Compare directions. Ask @critic for counterexamples."}])
    );
    assert_eq!(report["replay"]["changed"], false);
    assert_eq!(
        report["replay"]["after"]["steps"][0]["handler"],
        "agent:reviewer"
    );
    assert_eq!(read(&path)?, BASE);

    let required = BASE.replace(
        "- handler: agent:reviewer",
        "- handler: agent:critic\n        - handler: agent:reviewer",
    );
    fs::write(&proposal, &required)?;
    let handoff = events
        .iter()
        .find(|event| event["kind"] == "workflow_engine_handoff")
        .unwrap();
    let linked = improve(&rt, &task, &path, &proposal, handoff["id"].as_i64(), false)?;
    assert_eq!(linked["evidence"], *handoff);
    assert_eq!(linked["source"], report["source"]);
    let id = report["source"]["id"].as_i64().unwrap();
    let report = improve(&rt, &task, &path, &proposal, Some(id), true)?;
    assert_eq!(report["applied"], true);
    assert_eq!(report["replay"]["changed"], true);
    let steps = &report["replay"]["after"]["steps"];
    assert_eq!(steps[0]["handler"], "agent:critic");
    assert_eq!(steps[0]["wait"], true);
    assert_eq!(steps[1]["handler"], "agent:reviewer");
    assert_eq!(steps[1]["order"], 2);
    assert_eq!(read(&path)?, required);
    assert_eq!(rt.store.get(&task.id)?, task);
    assert_eq!(history()?, events);
    let future = start(&rt, &path)?;
    assert_eq!(
        future.data["agent_workflow"]["digest"],
        report["proposal_digest"]
    );
    Ok(())
}

#[test]
fn replacing_the_final_reviewer_only_changes_future_deliveries() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("next.yaml");
    fs::write(&path, BASE)?;
    let original = start(&rt, &path)?;
    candidate(&rt, &original)?;
    let replacement = BASE.replace("agent:reviewer", "agent:critic");
    fs::write(&proposal, &replacement)?;
    let report = improve(&rt, &original, &path, &proposal, None, true)?;
    assert_eq!(report["applied"], true);
    assert_eq!(
        report["replay"]["after"]["steps"][0]["handler"],
        "agent:critic"
    );
    assert_eq!(read(&path)?, replacement);
    let future = start(&rt, &path)?;
    let resolve =
        |task: &Task| crate::workflow::roles::resolve(task, "brainstorm_verify", &Value::Null);
    assert_eq!(
        resolve(&rt.store.get(&original.id)?)?.as_deref(),
        Some("reviewer")
    );
    assert_eq!(resolve(&future)?.as_deref(), Some("critic"));
    Ok(())
}

#[test]
fn reject_changed_base_invalid_proposal_and_relocated_prompt() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let draft = dir.path().join("draft");
    fs::create_dir(&draft)?;
    let proposal = draft.join("next.yaml");
    fs::write(&path, BASE)?;
    let task = start(&rt, &path)?;
    candidate(&rt, &task)?;
    let apply = || improve(&rt, &task, &path, &proposal, None, true);
    for invalid in [
        BASE.replace("agent:reviewer", "agent:unknown"),
        BASE.replace("agent:reviewer", "agent:host"),
        BASE.replace(
            "agent:reviewer",
            "agent:critic\n        - handler: agent:critic",
        ),
        BASE.replace("agent:reviewer", "agent:critic\n          async: true"),
    ] {
        fs::write(&proposal, invalid)?;
        assert!(apply().is_err());
        assert_eq!(read(&path)?, BASE);
    }
    fs::write(&proposal, BASE.replace("Compare directions.", "host.md"))?;
    fs::write(draft.join("host.md"), "Different instructions.")?;
    fs::write(dir.path().join("host.md"), "Unrelated instructions.")?;
    assert!(
        apply()
            .unwrap_err()
            .to_string()
            .contains("resolves differently")
    );
    assert_eq!(read(&path)?, BASE);
    fs::write(dir.path().join("host.md"), "Different instructions.")?;
    improve(&rt, &task, &path, &proposal, None, false)?;
    let changed = BASE.replace("Compare directions.", "Changed by another editor.");
    fs::write(&path, &changed)?;
    assert!(apply().unwrap_err().to_string().contains("changed"));
    assert_eq!(read(&path)?, changed);
    Ok(())
}

#[test]
fn reject_foreign_and_incomplete_events_without_guessing_success() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let path = dir.path().join("current.yaml");
    let proposal = dir.path().join("proposal.json");
    fs::write(&path, BASE)?;
    let task = start(&rt, &path)?;
    let other = start(&rt, &path)?;
    let mut definition = config::load(&path)?["definition"].clone();
    definition["roles"]["critic"]["description"] = json!("Challenge early consensus.");
    fs::write(&proposal, definition.to_string())?;
    let apply = |id| improve(&rt, &task, &path, &proposal, id, true);
    assert!(
        apply(None)
            .unwrap_err()
            .to_string()
            .contains("no workflow_hook")
    );
    let id = rt.store.write(|db| {
        db.event(
            "workflow_hook",
            json!({"role":"host","event":"after_agent","status":"candidate"}),
            Some(&other),
            None,
        )
    })?;
    assert!(
        apply(Some(id))
            .unwrap_err()
            .to_string()
            .contains("does not belong")
    );
    let id = rt.store.write(|db| {
        db.event(
            "workflow_hook",
            json!({"role":"host","event":"after_agent"}),
            Some(&task),
            None,
        )
    })?;
    assert!(apply(Some(id)).unwrap_err().to_string().contains("status"));
    assert_eq!(read(&path)?, BASE);
    Ok(())
}
