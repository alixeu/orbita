use super::*;
use crate::orchestration::{dag, model::WorkState};
use crate::test_support::{local_runtime, write_script};
use std::fs;

fn fixture(dir: &Path) -> Result<(Runtime, Task, String, Value)> {
    fixture_with_rules(dir, false)
}

fn fixture_with_rules(dir: &Path, tool_rules: bool) -> Result<(Runtime, Task, String, Value)> {
    let executable = dir.join("fixture.mjs");
    write_script(&executable, include_str!("fake-pi.mjs"), 0o700)?;
    let rt = local_runtime(
        dir,
        &format!(
            "[pi]\nbinary={executable:?}\nmodel='fixture/default'\n[pi.agents.review]\nmodel='fixture/critic'\n[checks.unit]\nargv=['true']\n[run]\nstep_timeout=15\npi_idle_timeout=10\nmax_tool_calls=2\n"
        ),
    )?;
    let mut definition = json!({"name":"development","entry":"developer","hooks":{},"roles":{
        "developer":{"prompt":"hidden author instructions","hooks":{"after_tool":[{"handler":"agent:critic","tool":"read","async":true,"prompt":"Which recovery step is missing?"}],"after_agent":[
            {"handler":"agent:critic"},{"handler":"run_checks"},{"handler":"agent:code_reviewer"}]}},
        "critic":{"prompt":"Find independent counterexamples","model":"review"},
        "code_reviewer":{"prompt":"unrelated reviewer instructions"}}});
    definition["roles"]["developer"]["hooks"]["before_agent"] =
        json!([{"handler":"agent:critic","async":true}]);
    definition["hooks"]["after_workflow"] =
        json!([{"handler":"agent:critic","async":true,"prompt":"What should change next?"}]);
    if tool_rules {
        definition["roles"]["critic"]["hooks"] = json!({
            "before_agent":[{"handler":"github_sync","async":true}],
            "before_tool":[{"tool":"write","handler":"tool:notify_local","recipient":"local","async":true,
                "matcher":{"mode":"all","conditions":[{"field":"input.path","op":"equals","value":"hook-write"}]}}],
            "after_tool":[{"tool":"read","handler":"github_sync","async":true,
                "matcher":{"mode":"all","conditions":[{"field":"outcome.status","op":"equals","value":"succeeded"}]}},
                {"tool":"read","handler":"tool:notify_local","recipient":"local","async":true,
                 "matcher":{"mode":"all","conditions":[{"field":"outcome.status","op":"equals","value":"failed"}]}},
                {"tool":"thread_read","handler":"tool:notify_local","recipient":"local","async":true,
                "matcher":{"mode":"all","conditions":[
                    {"field":"context.cwd","op":"equals","value":rt.root},
                    {"field":"context.parent_call_id","op":"equals","value":"call_0"},
                    {"field":"receipt.version","op":"not_equals","value":0}
                ]}}]
        });
        definition["roles"]["developer"]["hooks"]["after_tool"].as_array_mut().unwrap().push(json!({
            "tool":"read","handler":"agent:critic","async":true,"prompt":"Which recovery step is missing?",
            "model":"default","thinking":"low",
            "matcher":{"mode":"all","conditions":[{"field":"outcome.status","op":"equals","value":"failed"}]}
        }));
    }
    let snapshot =
        json!({"version":1,"definition":definition,"digest":canonical_digest(&definition)});
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local(
            &crate::settings::spec_from_text("Review crash recovery")?,
            json!({"agent_workflow":snapshot}),
        )?;
        let task = db.test_transition(&task, "implement", "planned", Value::Null, Value::Null)?;
        let run = db.start(&task)?;
        for (session, text) in [
            ("author-session", "secret evidence"),
            ("different-session", "unrelated evidence"),
        ] {
            let data = json!({"phase":"implement","role":"developer","session_id":session});
            db.event("pi_session", data.clone(), Some(&task), Some(&run))?;
            db.event(
                "agent_reply",
                crate::patch(&data, json!({"text":text})),
                Some(&task),
                Some(&run),
            )?;
        }
        Ok((task, run))
    })?;
    let context = json!({"session_id":"author-session","workflow_role":"developer","workflow_hook_chain":["agent:developer","agent:critic"],
        "workflow_hook_event":"after_agent","candidate":"secret evidence","history":"hidden history",
        "references":[{"thread_id":task.id,"message_id":"msg-1","body":"hidden body"}]});
    Ok((rt, task, run, context))
}

const HOOK_USAGE_PEER: &str = r#"#!/usr/bin/env node
import assert from 'node:assert/strict';
import { appendFileSync, readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const arg = name => process.argv[process.argv.indexOf(name) + 1];
const file = arg('--session');
const header = JSON.parse(readFileSync(file, 'utf8').split('\n')[0]);
const context = JSON.parse(readFileSync(process.env.ORBITA_CONTEXT, 'utf8'));
assert.equal(context.agent_workflow, true);
const mode = readFileSync('hook-usage-mode', 'utf8').trim();
const send = frame => console.log(JSON.stringify(frame));
const response = (id, data) => send({type:'response',id,success:true,data});
const snapshot = (id, tokens) => send({type:'extension_ui_request',method:'input',id,
  title:'orbita:context_usage:'+context.token,
  placeholder:JSON.stringify({tokens,contextWindow:4096})});
for await (const line of createInterface({input:process.stdin})) {
  const frame = JSON.parse(line);
  switch (frame.type) {
    case 'get_state':
      response(frame.id,{sessionFile:file,sessionId:header.id,model:{provider:'fixture',id:'critic'}});
      break;
    case 'get_commands':
      response(frame.id,{commands:[{source:'extension',name:'orbita-protocol'}]});
      break;
    case 'prompt':
      response(frame.id,{disposition:'started'});
      send({type:'turn_start',turnIndex:0});
      send({type:'message_end',message:{role:'assistant',stopReason:'toolUse',
        content:[{type:'toolCall',id:'read-1',name:'read',arguments:{path:'proposal.md'}}],
        usage:{input:10,output:2,cacheRead:4,cacheWrite:1,totalTokens:17}}});
      send({type:'tool_execution_start',toolName:'read',toolCallId:'read-1',args:{path:'proposal.md'}});
      send({type:'tool_execution_end',toolName:'read',toolCallId:'read-1',isError:false,result:{content:[{type:'text',text:'proposal'}]}});
      send({type:'message_end',message:{role:'toolResult',toolName:'read',toolCallId:'read-1',isError:false,
        content:[{type:'text',text:'proposal'}],
        usage:{input:2,output:1,cacheRead:0,cacheWrite:0,totalTokens:3}}});
      if (mode === 'duplicate') {
        send({type:'tool_execution_start',toolName:'read',toolCallId:'read-1',args:{path:'proposal.md'}});
      }
      snapshot('context-1',123);
      break;
    case 'extension_ui_response':
      appendFileSync('hook-usage-responses',JSON.stringify(frame)+'\n');
      if (frame.id === 'context-1' && mode === 'fault') {
        send({type:'agent_settled',aborted:true});
        break;
      }
      if (frame.id === 'context-1' && mode === 'crash') process.exit(7);
      if (frame.id === 'context-1') {
        send({type:'turn_end',turnIndex:0});
        send({type:'compaction_end',reason:'auto',aborted:false,
          result:{usage:{input:1,output:2,cacheRead:0,cacheWrite:0,totalTokens:3}}});
        send({type:'turn_start',turnIndex:1});
        send({type:'message_end',message:{role:'assistant',stopReason:'stop',
          content:[{type:'text',text:'Reviewing the result.'}],
          usage:{input:20,output:3,cacheRead:6,cacheWrite:2,totalTokens:31}}});
        snapshot('context-2',null);
        break;
      }
      if (frame.id === 'context-2') {
        send({type:'turn_end',turnIndex:1});
        send({type:'turn_start',turnIndex:2});
        const message = {role:'assistant',stopReason:'stop',
          content:[{type:'text',text:'{\"passed\":true,\"feedback\":\"Usage was checked.\"}' }]};
        if (mode === 'complete') {
          message.usage = {input:4,output:1,cacheRead:2,cacheWrite:0,totalTokens:7};
        }
        send({type:'message_end',message});
        snapshot('context-3',null);
        break;
      }
      assert.equal(frame.id,'context-3');
      send({type:'turn_end',turnIndex:2});
      send({type:'agent_settled',aborted:false});
      break;
    default:
      throw Error('Unexpected RPC request '+frame.type);
  }
}
"#;

#[test]
#[ignore = "requires npm ci --prefix tests/offline"]
fn pinned_pi_extra_hook_full_access() -> Result<()> {
    let offline = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/offline");
    let modules = std::env::var_os("ORBITA_TEST_MODULES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| offline.join("node_modules"))
        .canonicalize()?;
    let package = "@earendil-works/pi-coding-agent";
    let manifest = |dir: &Path| -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            dir.join("package.json"),
        )?)?)
    };
    assert_eq!(
        manifest(&modules.join(package))?["version"],
        manifest(&offline)?["dependencies"][package]
    );
    let cli = modules.join(".bin/pi");
    let dir = tempfile::tempdir()?;
    let (mut rt, task, source, context) = fixture_with_rules(dir.path(), true)?;
    rt.settings.max_tool_calls = 6;
    let root = &rt.root;
    fs::create_dir(root.join(".pi"))?;
    for file in ["AGENTS.md", ".pi/SYSTEM.md", ".pi/APPEND_SYSTEM.md"] {
        fs::write(root.join(file), "HOOK_CONTEXT_CANARY")?;
    }
    fs::create_dir(root.join("profile"))?;
    fs::write(
        root.join("profile/settings.json"),
        r#"{"defaultTools":["read"],"codemode":{"mode":"on"}}"#,
    )?;
    fs::write(root.join("profile/models.json"), json!({"providers":{"fixture":{
            "api":"openai-completions", "baseUrl":"https://fixture.invalid/v1", "apiKey":"fixture", "models":[{"id":"critic"},{"id":"default","reasoning":true}]}}}).to_string())?;
    fs::write(
        root.join("provider.mjs"),
        include_str!("offline-provider.mjs"),
    )?;
    write_script(
        &root.join("fixture.mjs"),
        format!(
            r#"#!/bin/sh
exec env -i PATH="$PATH" HOME="$PWD" TMPDIR="$PWD" PI_OFFLINE=1 PI_CODING_AGENT_DIR="$PWD/profile" ORBITA_CONTEXT="$ORBITA_CONTEXT" node --import ./provider.mjs {cli:?} "$@"
"#
        ),
        0o700,
    )?;
    let verdict = run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "pinned",
    )?;
    assert_eq!(verdict["passed"], true);
    let started = rt
        .store
        .task_events(&task, "workflow_hook_agent_started", 20)?
        .into_iter()
        .find(|event| event["data"]["key"] == "pinned")
        .context("Missing pinned Reviewer start")?;
    let reviewer_session = string(&started["data"], "session_id")?;
    let mut pi_traces = rt.store.task_events(&task, "pi_trace", 100)?;
    pi_traces.retain(|event| event["data"]["loop_session_id"] == reviewer_session);
    pi_traces.sort_by_key(|event| event["id"].as_i64());
    let reads = pi_traces
        .iter()
        .filter(|event| {
            event["data"]["type"] == "tool_execution_end" && event["data"]["toolName"] == "read"
        })
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 1, "{pi_traces:?}");
    let read = reads[0];
    assert_eq!(read["data"]["isError"], false);
    assert_eq!(read["data"]["parentToolCallId"], "call_0");
    assert!(read["data"]["toolCallId"].as_str().is_some());
    assert!(read["data"].get("args").is_none());
    assert!(read["data"].get("result").is_none());
    assert!(read["data"].get("content").is_none());
    let contexts = pi_traces
        .iter()
        .filter(|event| event["data"]["type"] == "context_usage")
        .collect::<Vec<_>>();
    assert!(!contexts.is_empty(), "{pi_traces:?}");
    assert!(read["id"].as_i64() < contexts[0]["id"].as_i64());
    assert_eq!(read["task_id"], task.id);
    assert_eq!(read["revision"], task.revision);
    assert_eq!(read["run_id"], source);
    assert_eq!(read["data"]["loop_role"], "critic");
    assert_eq!(read["data"]["loop_session_id"], reviewer_session);
    assert_eq!(fs::read_to_string(root.join("hook-write"))?, "hook");
    let events = rt
        .store
        .task_events(&task, "workflow_hook_agent_tool", 10)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data"]["parent_call_id"], "call_0");
    assert_ne!(events[0]["data"]["call_id"], "call_0");
    let hooks = rt.store.task_events(&task, "workflow_hook", 10)?;
    assert_eq!(hooks.len(), 5);
    assert_eq!(
        hooks
            .iter()
            .filter(|hook| hook["data"]["tool"] == "read"
                && hook["data"]["receipt"]["state"] == "skipped")
            .count(),
        1
    );
    for name in ["write", "read", "thread_read"] {
        let matches = hooks
            .iter()
            .filter(|hook| {
                hook["data"]["tool"] == name && hook["data"]["receipt"]["state"] == "registered"
            })
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["data"]["parent_tool_call_id"], "call_0");
        assert_eq!(matches[0]["data"]["receipt"]["state"], "registered");
    }
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_hook_tool_reserved", 10)?
            .len(),
        2
    );
    assert!(
        hooks
            .iter()
            .any(|hook| hook["data"]["parent_tool_call_id"] == "call_0"
                && hook["data"]["receipt"]["state"] == "registered")
    );
    // The script, nested write and its notification need three attempts.
    // Reject before Pi can write, even though Pi itself only sees two starts.
    let mut limited = rt.research_runtime();
    limited.settings.max_tool_calls = 2;
    fs::remove_file(root.join("hook-write"))?;
    let error = run(
        &limited,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "limited",
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("budget exhausted"),
        "{error:#}"
    );
    assert!(!root.join("hook-write").exists());
    let sessions = rt.store.directory.join("sessions");
    private_directory(&sessions)?;
    let parent = sessions.join(format!("{}.jsonl", id()));
    fs::write(
        &parent,
        format!(
            "{}\n",
            json!({"type":"session","version":3,"id":"author-session","cwd":root})
        ),
    )?;
    rt.store.event("pi_session", json!({"session_id":"author-session","session_file":parent,"phase":"implement","workflow_role":"developer"}), Some(&task), Some(&source))?;
    let mut fork = context.clone();
    fork["workflow_hook_async"] = json!(true);
    fork["candidate"] = json!("frozen-trigger");
    let mut forged = fork.clone();
    forged["session_id"] = json!("different-session");
    assert!(super::fork::freeze(&rt, &task, &source, &forged, &parent, "Which step?").is_err());
    forged = fork.clone();
    forged["workflow_role"] = json!("critic");
    assert!(super::fork::freeze(&rt, &task, &source, &forged, &parent, "Which step?").is_err());
    fork["fork"] = super::fork::freeze(
        &rt,
        &task,
        &source,
        &fork,
        &parent,
        "Which recovery step is missing?",
    )?;
    fs::OpenOptions::new().append(true).open(&parent)?.write_all(b"{\"id\":\"later\",\"type\":\"message\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"hidden history\"}}\n")?;
    let answer = run(
        &rt,
        &task,
        &source,
        "implement",
        &fork,
        "critic",
        "pinned-fork",
    )?;
    assert_eq!(answer["feedback"], "Replay the journal");
    let receipts = rt
        .store
        .task_events(&task, "workflow_hook_agent_settled", 10)?;
    let receipt = &receipts
        .iter()
        .find(|e| e["data"]["key"] == "pinned-fork")
        .unwrap()["data"];
    assert_eq!(receipt["thread_id"], receipt["session_id"]);
    assert_ne!(receipt["session_id"], "author-session");
    assert_eq!(receipt["source_session"], "author-session");
    assert_eq!(
        receipt["context_digest"],
        canonical_digest(&fork["fork"]["context"])
    );
    for (call, failed, count) in [
        ("frozen-trigger", false, 3),
        ("frozen-trigger-failed", true, 4),
    ] {
        let trigger = json!({"session_id":"author-session","workflow_role":"developer","tool":"read","tool_call_id":call,
        "tool_args":{"path":"recovery.md","token":"hidden body"},"tool_error":failed,
        "tool_result":{"content":"secret evidence"}});
        let dispatch = || {
            lifecycle::agent(
                &rt,
                &task,
                &source,
                "implement",
                &trigger,
                "after_tool",
                &parent,
                root,
                "fixture/default",
            )
        };
        dispatch()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let result = loop {
            let results = rt.store.task_events(&task, "workflow_hook_result", 10)?;
            if let Some(event) = results.iter().find(|e| e["data"]["tool_call_id"] == call) {
                break event["data"].clone();
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "Missing asynchronous fork result"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        };
        assert_eq!(result["state"], "completed", "{result}");
        assert!(result["check"].is_null());
        dispatch()?;
        let receipts = rt
            .store
            .task_events(&task, "workflow_hook_agent_settled", 10)?;
        assert_eq!(receipts.len(), count);
        let receipt = &receipts
            .iter()
            .find(|e| e["data"]["key"] == result["key"])
            .unwrap()["data"];
        assert_eq!(receipt["session_id"], result["agent_session_id"]);
        assert_eq!(
            receipt["model"],
            if failed {
                "fixture/default"
            } else {
                "fixture/critic"
            }
        );
        assert_eq!(
            receipt["thinking"],
            if failed { json!("low") } else { Value::Null }
        );
        assert_eq!(receipt["result"]["feedback"], "Replay the journal");
        let child_path = sessions.join(format!("{}.jsonl", string(receipt, "session_id")?));
        let recording = fs::read_to_string(child_path)?;
        let header: Value =
            serde_json::from_str(recording.lines().next().context("Missing fork header")?)?;
        assert_eq!(header["id"], receipt["session_id"]);
        assert_eq!(header["parentSession"], json!(parent));
        assert!(recording.contains("Replay the journal"));
        assert!(recording.contains("recovery.md"));
        assert!(recording.contains(if failed { "failed" } else { "succeeded" }));
        assert!(!recording.contains("hidden history"));
        assert!(!recording.contains("secret evidence"));
        assert!(!recording.contains("hidden body"));
        let suppressed = rt
            .store
            .task_events(&task, "workflow_hook_suppressed", 10)?;
        assert_eq!(suppressed.len(), count - 1);
        assert!(
            suppressed
                .iter()
                .any(|event| event["data"]["session_id"] == receipt["session_id"]
                    && event["data"]["event"] == "before_agent")
        );
        assert_eq!(receipt["source_entry"], "later");
    }
    fs::write(
        root.join(".loop.toml"),
        fs::read_to_string(root.join(".loop.toml"))?
            .replace("max_tool_calls=2", "max_tool_calls=4"),
    )?;
    crate::workflow::chat::check_pinned_chat(root, &rt.state_home)?;
    Ok(())
}

#[test]
fn extra_hook_has_native_tools_and_task_collaboration_in_an_isolated_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    fs::write(rt.root.join("verdict"), r#"{"passed":true}"#)?;
    run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "loadout",
    )?;
    let captured: Value = serde_json::from_slice(&fs::read(rt.root.join("loadout"))?)?;
    let args = captured["args"].as_array().unwrap();
    for arg in [
        "--no-approve",
        "--no-extensions",
        "--no-mcp",
        "--no-context-files",
        "--no-skills",
        "--no-prompt-templates",
        "--system-prompt",
        "--offline",
    ] {
        assert!(args.contains(&json!(arg)), "Missing {arg} in {args:?}");
    }
    assert!(!args.contains(&json!("--no-builtin-tools")));
    let config = &captured["context"];
    assert_eq!(config["agent_workflow"], true);
    assert_eq!(config["disable_evidence_tools"], true);
    assert_eq!(config["max_tool_calls"], 2);
    for field in [
        "agent_chat",
        "file_access",
        "write_paths",
        "workflow_visible_tools",
        "direct_guard",
        "operations",
        "web_research",
    ] {
        assert!(config.get(field).is_none(), "{field}");
    }
    assert_eq!(config["workflow_tools"], json!(tools::schemas(&task)));
    let active = args[args.iter().position(|arg| arg == "--tools").unwrap() + 1]
        .as_str()
        .unwrap();
    assert_eq!(
        active,
        "read,write,edit,bash,grep,find,ls,codemode,orchestrator_capabilities,task_status,task_cancel,thread_list,thread_read,thread_send,request_decision"
    );
    Ok(())
}

#[test]
fn hook_usage_is_projected_per_assistant_message_with_live_context_clear() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    write_script(&dir.path().join("fixture.mjs"), HOOK_USAGE_PEER, 0o700)?;
    fs::write(rt.root.join("hook-usage-mode"), "complete")?;
    run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "usage-success",
    )?;

    let replies = fs::read_to_string(rt.root.join("hook-usage-responses"))?;
    let replies = replies
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert!(
        replies.iter().all(|reply| reply["value"] == "recorded"),
        "{replies:?}"
    );
    assert!(
        replies.iter().all(|reply| reply["cancelled"] != true),
        "{replies:?}"
    );

    let started = rt
        .store
        .task_events(&task, "workflow_hook_agent_started", 10)?
        .into_iter()
        .find(|event| event["data"]["key"] == "usage-success")
        .context("Missing Reviewer hook start")?;
    assert_eq!(started["data"]["role"], "critic");
    let session = string(&started["data"], "session_id")?;
    let launch = rt
        .store
        .task_events(&task, "pi_session", 20)?
        .into_iter()
        .find(|event| event["data"]["session_id"] == session)
        .context("Missing Reviewer Pi session")?;
    assert_eq!(launch["data"]["hook_key"], "usage-success");
    assert_eq!(launch["data"]["workflow_role"], "critic");
    assert_eq!(launch["run_id"], source);

    let mut traces = rt.store.task_events(&task, "pi_trace", 40)?;
    traces.retain(|event| event["data"]["loop_session_id"] == session);
    traces.sort_by_key(|event| event["id"].as_i64());
    let reads = traces
        .iter()
        .filter(|event| {
            event["data"]["type"] == "tool_execution_end"
                && event["data"]["toolName"] == "read"
                && event["data"]["toolCallId"] == "read-1"
        })
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 1, "{traces:?}");
    let read = reads[0];
    assert_eq!(read["data"]["isError"], false);
    assert_eq!(read["data"]["parentToolCallId"], Value::Null);
    assert!(read["data"].get("args").is_none());
    assert!(read["data"].get("result").is_none());
    assert!(read["data"].get("content").is_none());
    assert_eq!(traces.len(), 9, "{traces:?}");
    assert_eq!(read["task_id"], task.id);
    assert_eq!(read["revision"], task.revision);
    assert_eq!(read["run_id"], source);
    assert_eq!(read["data"]["loop_role"], "critic");
    assert_eq!(read["data"]["loop_session_id"], session);
    for event in &traces {
        let data = &event["data"];
        assert_eq!(event["task_id"], task.id);
        assert_eq!(event["revision"], task.revision);
        assert_eq!(event["run_id"], source);
        assert_eq!(data["loop_role"], "critic");
        assert_eq!(data["loop_session_role"], "critic");
        assert_eq!(data["loop_phase"], "hook_agent");
        assert_eq!(data["loop_session_id"], session);
        assert_eq!(data["loop_model"], "fixture/critic");
        assert_eq!(data["workflow_hook_key"], "usage-success");
    }
    let assistant = traces
        .iter()
        .filter(|event| {
            event["data"]["type"] == "message_end"
                && event["data"]["message"]["role"] == "assistant"
        })
        .collect::<Vec<_>>();
    assert_eq!(assistant.len(), 3, "{traces:?}");
    assert_eq!(assistant[0]["data"]["message"]["usage"]["input"], 10);
    assert_eq!(assistant[0]["data"]["message"]["usage"]["cacheRead"], 4);
    assert_eq!(assistant[1]["data"]["message"]["usage"]["input"], 20);
    assert_eq!(assistant[1]["data"]["message"]["usage"]["cacheWrite"], 2);
    assert_eq!(assistant[2]["data"]["message"]["usage"]["input"], 4);
    assert_eq!(assistant[2]["data"]["message"]["usage"]["cacheRead"], 2);
    assert!(traces.iter().any(|event| {
        event["data"]["type"] == "message_end"
            && event["data"]["message"]["role"] == "toolResult"
            && event["data"]["message"]["usage"]["totalTokens"] == 3
    }));
    assert_eq!(
        traces
            .iter()
            .filter(|event| event["data"]["type"] == "context_usage")
            .count(),
        3
    );
    let contexts = traces
        .iter()
        .filter(|event| event["data"]["type"] == "context_usage")
        .collect::<Vec<_>>();
    assert_eq!(contexts[0]["data"]["contextUsage"]["tokens"], 123);
    assert!(read["id"].as_i64() < contexts[0]["id"].as_i64());
    assert_eq!(contexts[1]["data"]["contextUsage"]["tokens"], Value::Null);
    assert_eq!(contexts[2]["data"]["contextUsage"]["tokens"], Value::Null);

    let projected = rt
        .store
        .read(|db| crate::workflow::activity::executions(db, &task))?;
    let metrics = &projected[&launch["id"].as_i64().context("Missing launch event ID")?];
    assert_eq!(metrics["context_tokens"], Value::Null);
    assert_eq!(metrics["context_window"], 4096);
    assert_eq!(metrics["tokens"], 61);
    assert_eq!(metrics["input"], 37);
    assert_eq!(metrics["output"], 9);
    assert_eq!(metrics["cache_read"], 12);
    assert_eq!(metrics["cache_write"], 3);
    assert_eq!(metrics["cache_hit_rate"], 12.0 / 52.0);
    assert_eq!(metrics["partial"], false);
    Ok(())
}

#[test]
fn hook_usage_without_a_provider_receipt_keeps_known_totals_partial() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    write_script(&dir.path().join("fixture.mjs"), HOOK_USAGE_PEER, 0o700)?;
    fs::write(rt.root.join("hook-usage-mode"), "unreported")?;
    run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "usage-unreported",
    )?;
    let session = rt
        .store
        .task_events(&task, "workflow_hook_agent_started", 10)?
        .into_iter()
        .find(|event| event["data"]["key"] == "usage-unreported")
        .context("Missing unreported Reviewer hook start")?["data"]["session_id"]
        .clone();
    let launch = rt
        .store
        .task_events(&task, "pi_session", 20)?
        .into_iter()
        .find(|event| event["data"]["session_id"] == session)
        .context("Missing unreported Reviewer Pi session")?;
    let projected = rt
        .store
        .read(|db| crate::workflow::activity::executions(db, &task))?;
    let metrics = &projected[&launch["id"].as_i64().context("Missing launch event ID")?];
    assert_eq!(metrics["tokens"], 54);
    assert_eq!(metrics["partial"], true);
    assert_eq!(metrics["context_tokens"], Value::Null);
    assert!(metrics.get("input").is_none(), "{metrics}");
    assert!(metrics.get("cache_read").is_none(), "{metrics}");
    assert!(metrics.get("cache_hit_rate").is_none(), "{metrics}");
    Ok(())
}

#[test]
fn hook_native_tool_receipts_reject_reused_pi_call_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    write_script(&dir.path().join("fixture.mjs"), HOOK_USAGE_PEER, 0o700)?;
    fs::write(rt.root.join("hook-usage-mode"), "duplicate")?;
    let error = run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "usage-duplicate",
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("Duplicate Pi tool call ID"),
        "{error:#}"
    );

    let session = rt
        .store
        .task_events(&task, "workflow_hook_agent_started", 10)?
        .into_iter()
        .find(|event| event["data"]["key"] == "usage-duplicate")
        .context("Missing duplicate-call Reviewer start")?["data"]["session_id"]
        .clone();
    let traces = rt
        .store
        .task_events(&task, "pi_trace", 20)?
        .into_iter()
        .filter(|event| event["data"]["loop_session_id"] == session)
        .collect::<Vec<_>>();
    assert_eq!(
        traces
            .iter()
            .filter(|event| {
                event["data"]["type"] == "tool_execution_end"
                    && event["data"]["toolName"] == "read"
                    && event["data"]["toolCallId"] == "read-1"
            })
            .count(),
        1,
        "{traces:?}"
    );
    assert!(
        !traces
            .iter()
            .any(|event| event["data"]["type"] == "context_usage")
    );
    Ok(())
}

#[test]
fn hook_usage_survives_a_failed_reviewer_after_real_receipts() -> Result<()> {
    for mode in ["fault", "crash"] {
        let dir = tempfile::tempdir()?;
        let (rt, task, source, context) = fixture(dir.path())?;
        write_script(&dir.path().join("fixture.mjs"), HOOK_USAGE_PEER, 0o700)?;
        fs::write(rt.root.join("hook-usage-mode"), mode)?;
        let error = run(
            &rt,
            &task,
            &source,
            "implement",
            &context,
            "critic",
            &format!("usage-{mode}"),
        )
        .unwrap_err();
        assert!(!format!("{error:#}").is_empty());

        let replies = fs::read_to_string(rt.root.join("hook-usage-responses"))?;
        let reply: Value =
            serde_json::from_str(replies.lines().next().context("Missing route reply")?)?;
        assert_eq!(reply["value"], "recorded");
        let traces = rt.store.task_events(&task, "pi_trace", 20)?;
        let session = rt
            .store
            .task_events(&task, "workflow_hook_agent_started", 10)?
            .into_iter()
            .find(|event| event["data"]["key"] == format!("usage-{mode}"))
            .context("Missing failed Reviewer hook start")?["data"]["session_id"]
            .clone();
        let traces = traces
            .into_iter()
            .filter(|event| event["data"]["loop_session_id"] == session)
            .collect::<Vec<_>>();
        assert_eq!(traces.len(), 4, "mode={mode} traces={traces:?}");
        assert!(traces.iter().any(|event| {
            event["data"]["type"] == "message_end"
                && event["data"]["message"]["usage"]["totalTokens"] == 17
        }));
        assert!(traces.iter().any(|event| {
            event["data"]["type"] == "tool_execution_end"
                && event["data"]["toolName"] == "read"
                && event["data"]["toolCallId"] == "read-1"
                && event["data"]["isError"] == false
        }));
        assert!(traces.iter().any(|event| {
            event["data"]["type"] == "message_end"
                && event["data"]["message"]["role"] == "toolResult"
                && event["data"]["message"]["usage"]["totalTokens"] == 3
        }));
        assert!(traces.iter().any(|event| {
            event["data"]["type"] == "context_usage"
                && event["data"]["contextUsage"]["tokens"] == 123
        }));
    }
    Ok(())
}

#[test]
fn extra_hook_counts_nested_calls_before_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    fs::write(rt.root.join("over-budget"), "")?;
    let err = run(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        "critic",
        "budget",
    )
    .unwrap_err();
    assert!(err.to_string().contains("limit"), "{err:#}");
    assert!(
        rt.store
            .task_events(&task, "workflow_hook_agent_tool", 10)?
            .is_empty()
    );
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_hook_agent_fault", 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn hook_agent_requires_matching_native_metadata_before_permitting_side_effects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture_with_rules(dir.path(), true)?;
    for mode in ["missing", "mismatch"] {
        fs::write(rt.root.join("gate"), mode)?;
        let error = run(&rt, &task, &source, "implement", &context, "critic", mode).unwrap_err();
        assert!(error.to_string().contains("Invalid Pi"), "{error:#}");
        assert!(!rt.root.join("permitted").exists());
        assert!(
            rt.store
                .task_events(&task, "workflow_hook_tool_reserved", 10)?
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn stop_workflow_interrupts_sync_hook_during_native_execution() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, _) = fixture_with_rules(dir.path(), true)?;
    fs::write(rt.root.join("gate"), "hold")?;
    std::thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| {
            lifecycle::agent(
                &rt,
                &task,
                &source,
                "implement",
                &json!({"session_id":"author-session","candidate":"secret evidence"}),
                "after_agent",
                &rt.root.join("author.jsonl"),
                &rt.root,
                "fixture/default",
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !rt.root.join("permitted").exists() {
            ensure!(
                std::time::Instant::now() < deadline,
                "Native call did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let receipt = rt.stop_workflow(&task.id, task.revision)?;
        assert_eq!(receipt["unconfirmed"], json!([]));
        assert!(worker.join().unwrap().is_err());
        Ok(())
    })?;
    let cancelled = rt
        .store
        .task_events(&task, "workflow_hook_agent_cancelled", 10)?;
    assert_eq!(cancelled.len(), 1);
    assert_eq!(
        cancelled[0]["data"]["session_id"],
        fs::read_to_string(rt.root.join("permitted"))?
    );
    for event in ["workflow_hook_agent_settled", "workflow_engine_handoff"] {
        assert!(rt.store.task_events(&task, event, 10)?.is_empty());
    }
    let latest = rt
        .store
        .read(|db| db.events(Some(&task.id), 1, None, None))?;
    assert_eq!(latest[0]["kind"], "workflow_ended");
    Ok(())
}

#[test]
fn stalled_hook_cannot_approve_before_settlement_and_can_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut rt, task, source, context) = fixture(dir.path())?;
    rt.settings.pi_idle_timeout = 1;
    fs::write(rt.root.join("verdict"), r#"{"passed":true}"#)?;
    let stall = rt.root.join("stall");
    fs::write(&stall, "")?;
    let invoke = || {
        run(
            &rt,
            &task,
            &source,
            "implement",
            &context,
            "critic",
            "stall",
        )
    };
    let err = invoke().unwrap_err();
    assert!(err.to_string().contains("idle timeout"), "{err:#}");
    assert!(
        rt.store
            .task_events(&task, "workflow_hook_agent_settled", 10)?
            .is_empty()
    );
    fs::remove_file(stall)?;
    assert_eq!(invoke()?["passed"], true);
    Ok(())
}

#[test]
fn extra_role_reads_only_referenced_evidence_and_replays_its_real_verdict() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, context) = fixture(dir.path())?;
    let invoke = |ctx: &Value| {
        run(
            &rt,
            &task,
            &source,
            "implement",
            ctx,
            "critic",
            "candidate-1",
        )
    };
    let verdict = json!({"passed":false,"feedback":"Need a restart test"});
    fs::write(rt.root.join("verdict"), verdict.to_string())?;
    assert_eq!(invoke(&context)?, verdict);
    fs::write(rt.root.join("verdict"), r#"{"passed":true}"#)?;
    assert_eq!(invoke(&context)?, verdict);
    assert!(invoke(&crate::patch(&context, json!({"candidate":"different"}))).is_err());
    let calls = fs::read_to_string(rt.root.join("invocations"))?;
    assert_eq!(calls.lines().count(), 1);
    let evidence = rt
        .store
        .task_events(&task, "workflow_hook_agent_tool", 10)?;
    assert_eq!(evidence.len(), 1);
    assert_eq!(
        evidence[0]["data"]["source"]["session_id"],
        "author-session"
    );
    assert!(!evidence[0].to_string().contains("secret evidence"));
    let session = calls.trim();
    let events = rt
        .store
        .task_events(&task, "workflow_hook_agent_settled", 10)?;
    assert_eq!(events.len(), 1);
    let receipt = &events[0]["data"];
    assert_eq!(receipt["session_id"], session);
    // The editor checks the synchronous private receipt against the DAG.
    assert_eq!(receipt["thread_id"], receipt["orch_node_id"]);
    for kind in ["pi_session", "agent_reply"] {
        let events = rt.store.task_events(&task, kind, 1)?;
        assert_eq!(events[0]["data"]["thread_id"], session);
    }
    assert_eq!(evidence[0]["data"]["thread_id"], session);
    assert_eq!(receipt["source_session"], "author-session");
    assert_eq!(receipt["source_role"], "developer");
    assert_eq!(receipt["model"], "fixture/critic");
    rt.store.read(|db| {
        let node = dag::get_node(db, string(receipt, "orch_node_id")?)?;
        assert!(node.parent_id.is_some());
        assert_eq!(node.work_state, WorkState::Completed);
        assert_eq!(node.result.as_ref(), Some(&verdict));
        assert_eq!(db.agent_usage(Some(&task.id))?.totals.total, 9);
        Ok(())
    })?;
    let read = tools::call(
        &rt,
        &task,
        &source,
        "implement",
        &context,
        &json!({"name":"thread_read","args":{"view":"messages","thread_id":session}}),
    )?;
    assert_eq!(read["source"]["thread_id"], session);
    assert_eq!(read["source"]["node_id"], receipt["orch_node_id"]);
    let expected = verdict.to_string();
    assert!(crate::array_items(&read["messages"]).any(|m| m["text"] == expected.as_str()));
    rt.store.write(|db| db.abandon(&source))?;
    assert!(invoke(&context).unwrap_err().is::<StaleTask>());
    Ok(())
}

#[test]
fn only_settled_checks_reach_the_engine_and_the_native_reviewer_is_not_duplicated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, _) = fixture(dir.path())?;
    let context = json!({"session_id":"author-session","candidate":"secret evidence"});
    let emit = || {
        lifecycle::agent(
            &rt,
            &task,
            &source,
            "implement",
            &context,
            "after_agent",
            &rt.root.join("author.jsonl"),
            &rt.root,
            "fixture/default",
        )
    };
    let interrupt = rt.root.join("interrupt");
    let reply = rt.root.join("verdict");
    fs::write(&reply, r#"{"passed":true}"#)?;
    fs::write(&interrupt, "")?;
    assert!(!emit().unwrap_err().is::<lifecycle::RevisionRequired>());
    fs::remove_file(&interrupt)?;
    fs::write(&reply, "looks good")?;
    assert!(!emit().unwrap_err().is::<lifecycle::RevisionRequired>());
    assert!(
        rt.store
            .task_events(&task, "workflow_engine_handoff", 10)?
            .is_empty()
    );
    let faults = rt
        .store
        .task_events(&task, "workflow_hook_agent_fault", 10)?;
    assert_eq!(faults.len(), 2);
    for event in faults {
        let node = rt
            .store
            .read(|db| dag::get_node(db, string(&event["data"], "thread_id")?))?;
        assert_eq!(node.work_state, WorkState::Cancelled);
        assert!(node.result.is_none());
    }
    fs::write(reply, r#"{"passed":true}"#)?;
    emit()?;
    emit()?;
    let handoffs = rt.store.task_events(&task, "workflow_engine_handoff", 10)?;
    assert_eq!(handoffs.len(), 1);
    assert_eq!(
        handoffs[0]["data"]["stages"],
        json!(["run_checks", "agent:code_reviewer"])
    );
    assert_eq!(
        fs::read_to_string(rt.root.join("invocations"))?
            .lines()
            .count(),
        3
    );
    Ok(())
}

fn wait_for_result(rt: &Runtime, task: &Task, event: &str) -> Result<Value> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(record) = rt
            .store
            .task_events(task, "workflow_hook_result", 10)?
            .into_iter()
            .find(|r| r["data"]["event"] == event)
        {
            return Ok(record["data"].clone());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "Missing {event} result"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn promptless_before_agent_review_needs_no_pi_transcript() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, _) = fixture(dir.path())?;
    fs::write(
        rt.root.join("verdict"),
        r#"{"passed":true,"feedback":"Ready"}"#,
    )?;
    lifecycle::agent(
        &rt,
        &task,
        &source,
        "implement",
        &json!({"session_id":"author-session"}),
        "before_agent",
        &rt.root.join("missing.jsonl"),
        &rt.root,
        "fixture/default",
    )?;
    let result = wait_for_result(&rt, &task, "before_agent")?;
    assert_eq!(result["state"], "completed", "{result}");
    assert!(result["check"].is_null());
    assert!(result["question_digest"].is_null());
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_hook_agent_settled", 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn terminal_question_uses_the_recorded_entry_session_across_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, _) = fixture(dir.path())?;
    let sessions = rt.store.directory.join("sessions");
    private_directory(&sessions)?;
    let parent = sessions.join(format!("{}.jsonl", id()));
    fs::write(
        &parent,
        format!(
            "{}\n",
            json!({"type":"session","version":3,"id":"author-session","cwd":rt.root})
        ),
    )?;
    let (ended, ending) = rt.store.write(|db| {
        db.event("pi_session",json!({"session_id":"author-session","session_file":parent,"phase":"implement","workflow_role":"developer"}),Some(&task),Some(&source))?;
        let next = db.transition(&task,"review","recorded",Value::Null,Value::Null,Some(&source),0)?;
        let ending = db.start(&next)?;
        let ended = db.transition(&next,"done","recorded",Value::Null,Value::Null,Some(&ending),0)?;
        Ok((ended,ending))
    })?;
    let ctx = json!({"workflow_hook_event":"after_workflow","session_id":"author-session","workflow_role":"developer"});
    assert!(
        fork::parent(
            &rt,
            &ended,
            &ending,
            &crate::patch(&ctx, json!({"workflow_hook_event":"after_agent"}))
        )
        .is_err()
    );
    assert!(
        fork::parent(
            &rt,
            &ended,
            &ending,
            &crate::patch(&ctx, json!({"workflow_role":"critic"}))
        )
        .is_err()
    );
    lifecycle::workflow(&rt, &ended, &ending, "after_workflow")?;
    let result = wait_for_result(&rt, &ended, "after_workflow")?;
    assert_eq!(result["state"], "completed", "{result}");
    assert_eq!(result["session_id"], "author-session");
    assert!(result["question_digest"].is_string());
    let answers = rt.store.task_events(&ended, "workflow_suggestion", 10)?;
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["data"]["text"], "Inspect recovery");
    Ok(())
}

#[test]
fn async_reviewer_recovers_from_failed_read_without_reactivating_recorded_actions() -> Result<()> {
    for recorded in [false, true] {
        let dir = tempfile::tempdir()?;
        let (mut rt, task, source, mut context) = fixture_with_rules(dir.path(), true)?;
        rt.settings.max_tool_calls = 3;
        context["workflow_hook_async"] = json!(true);
        let task = if recorded {
            rt.store.write(|db| {
                db.transition(
                    &task,
                    "review",
                    "recorded",
                    Value::Null,
                    Value::Null,
                    Some(&source),
                    0,
                )
            })?
        } else {
            task
        };
        fs::write(rt.root.join("fail-read"), "")?;
        fs::write(
            rt.root.join("verdict"),
            r#"{"passed":true,"feedback":"read the source instead"}"#,
        )?;
        let result = run(
            &rt,
            &task,
            &source,
            "implement",
            &context,
            "critic",
            "recover",
        )?;
        assert_eq!(result["feedback"], "read the source instead");
        let calls = rt
            .store
            .task_events(&task, "workflow_hook_agent_tool", 10)?;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["data"]["tool"], "thread_read");
        assert_eq!(
            rt.store
                .task_events(&task, "workflow_hook_tool_reserved", 10)?
                .len(),
            usize::from(!recorded)
        );
        let suppressed = rt
            .store
            .task_events(&task, "workflow_hook_suppressed", 10)?;
        assert_eq!(suppressed.len(), usize::from(recorded));
        if recorded {
            assert_eq!(suppressed[0]["data"]["tool_call_id"], "missing");
            assert_eq!(suppressed[0]["data"]["reason"], "recorded_run");
        }
    }
    Ok(())
}

#[test]
fn asynchronous_hook_is_not_a_research_dependency_and_can_read_a_recorded_run() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, mut context) = fixture(dir.path())?;
    context["workflow_hook_async"] = json!(true);
    let next = rt.store.write(|db| {
        db.transition(
            &task,
            "review",
            "recorded",
            Value::Null,
            Value::Null,
            Some(&source),
            0,
        )
    })?;
    fs::write(
        rt.root.join("verdict"),
        r#"{"passed":true,"feedback":"checked after recording"}"#,
    )?;
    let result = run(
        &rt,
        &next,
        &source,
        "implement",
        &context,
        "critic",
        "after-recorded",
    )?;
    assert_eq!(result["feedback"], "checked after recording");
    rt.store.read(|db| {
        let version = dag::plan_version(&next);
        let root = dag::find_root_node(db, &next.id, next.revision, version)?.unwrap();
        assert_eq!(dag::direct_children(db, &root.node_id)?.len(), 1);
        assert!(dag::research_children(db, &root.node_id)?.is_empty());
        assert_eq!(db.get(&task.id)?.generation, next.generation);
        Ok(())
    })
}

#[test]
fn delegated_caller_cannot_restart_the_entry_through_a_hook() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run, _) = fixture(dir.path())?;
    rt.store.write(|db| {
        let parent = dag::open_independent_follow_up(db, &task, Some(&run), None, "counterexample", "Counterexample", "Check assumptions")?;
        db.event("pi_session", json!({"session_id":"delegated", "workflow_role":"critic", "orch_node_id":parent.node_id, "assignment_generation":parent.generation}), Some(&task), Some(&run))?;
        let context = json!({"workflow_role":"critic", "session_id":"delegated", "thread_id":parent.node_id});
        let mut request = Request {rt:&rt, task:&task, run:&run, phase:"research_analyze", context:&context, role:"developer", key:"nested"};
        request.chain()?;
        let error = request.start_child(db, "blocked").unwrap_err();
        assert!(error.to_string().contains("self_call_limit"), "{error:#}");
        request.role = "code_reviewer";
        let reviewer = request.start_child(db, "independent")?;
        assert_eq!(reviewer.parent_id.as_deref(), Some(parent.node_id.as_str()));
        Ok(())
    })
}

#[test]
fn recursion_unknown_role_and_invalid_answers_do_not_grant_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, source, mut context) = fixture(dir.path())?;
    let invoke =
        |ctx: &Value, role: &str| run(&rt, &task, &source, "implement", ctx, role, "recursive");
    assert!(invoke(&context, "missing").is_err());
    let forged = crate::patch(
        &context,
        json!({
            "workflow_role":"code_reviewer",
            "workflow_hook_chain":["agent:code_reviewer", "agent:critic"]
        }),
    );
    assert!(invoke(&forged, "critic").is_err());
    context["workflow_hook_chain"] = json!(["agent:other", "agent:critic"]);
    assert!(invoke(&context, "critic").is_err());
    context["workflow_hook_chain"] = json!(["agent:critic", "agent:developer", "agent:critic"]);
    assert!(invoke(&context, "critic").is_err());
    assert!(
        rt.store
            .task_events(&task, "workflow_hook_agent_started", 10)?
            .is_empty()
    );
    for answer in [
        "true",
        r#"{"passed":"true"}"#,
        r#"{"passed":true,"feedback":null}"#,
        r#"{"passed":false,"feedback":"  "}"#,
        r#"{"passed":false,"passed":true}"#,
    ] {
        assert!(verdict(answer).is_err(), "{answer}");
    }
    Ok(())
}
