use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

#[test]
fn live_chat_coalesces_bursts_and_resets_on_retry() {
    let (control, stream) = stream_pair();
    let delta = json!({"usage":{},"assistantMessageEvent":{"type":"text_delta","delta":"A"}});
    for _ in 0..10_000 {
        stream.record("message_update", &delta);
    }
    let batch = control.drain().unwrap();
    assert_eq!(batch.text, "A".repeat(10_000));
    assert!(control.drain().is_none());
    stream.record("message_update", &delta);
    stream.record("auto_retry_start", &Value::Null);
    stream.record("tool_execution_start", &json!({"args":{"text":"private"}}));
    stream.record("message_update", &json!({"message":{"role":"user"},"assistantMessageEvent":{"type":"text_delta","delta":"user"}}));
    stream.record("message_update", &delta);
    let batch = control.drain().unwrap();
    assert!(batch.reset);
    assert_eq!(batch.tools_started, 1);
    assert_eq!(batch.text, "A");
    let mut preview = String::new();
    ChatBatch::append_preview(&mut preview, &"你".repeat(100_000));
    ChatBatch::append_preview(&mut preview, "好!");
    assert!(preview.ends_with("你好!") && preview.len() <= 128 * 1024);
}

#[test]
fn live_progress_replaces_the_preview_and_preserves_only_public_receipts() {
    let (control, stream) = stream_pair();
    let mut view = ChatBatch::default();
    stream.record(
        "message_update",
        &json!({"assistantMessageEvent":{"type":"thinking_start"}}),
    );
    view.apply(control.drain().unwrap());
    assert_eq!(view.thinking, Some(true));
    stream.record(
        "message_update",
        &json!({"assistantMessageEvent":{"type":"thinking_delta","delta":"private"}}),
    );
    assert!(control.drain().is_none());
    stream.record(
        "message_update",
        &json!({"assistantMessageEvent":{"type":"text_delta","delta":"checking"}}),
    );
    view.apply(control.drain().unwrap());
    stream.record("message_end", &json!({"message":{"role":"assistant","stopReason":"toolUse",
        "content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"checking"},{"type":"toolCall","arguments":{"secret":true}}]}}));
    stream.record(
        "tool_execution_start",
        &json!({"toolName":"read","toolCallId":"a","args":{"path":"private"}}),
    );
    view.apply(control.drain().unwrap());
    assert_eq!(view.progress.as_deref(), Some("checking"));
    assert!(view.text.is_empty());
    assert_eq!(view.tools.as_ref().unwrap()[0].status, "running");
    stream.record(
        "tool_execution_end",
        &json!({"toolName":"read","toolCallId":"a","isError":false,
        "result":{"content":[{"type":"text","text":"secret"}]}}),
    );
    stream.record("message_start", &json!({"message":{"role":"assistant"}}));
    stream.record(
        "message_update",
        &json!({"assistantMessageEvent":{"type":"text_delta","delta":"done"}}),
    );
    view.apply(control.drain().unwrap());
    let tools = view.tools.as_ref().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].status, "ok");
    assert_eq!(stream.output_bytes("a"), Some(6));
    assert_eq!(view.text, "done");
    assert_eq!(stream.progress(), "checking");
    stream.begin_run();
    view.apply(control.drain().unwrap());
    assert!(view.text.is_empty() && view.tools.unwrap().is_empty());
    assert!(stream.progress().is_empty());
    assert!(stream.take_preview().is_empty());
}

fn live_chat(repo: &Path, script: &str) -> Result<Chat> {
    let fake = repo.join("pi");
    fs::write(&fake, script)?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
    fs::write(
        repo.join(".loop.toml"),
        format!(
            "[pi]\nbinary='{}'\nmodel='fixture/test'\nprofile='{}'\n[run]\npi_idle_timeout=5\n",
            fake.display(),
            repo.join("profile").display()
        ),
    )?;
    Chat::open_in(repo, &repo.join("home"))
}

#[test]
fn interleaved_invitations_keep_separate_previews_and_discard_uncommitted_text() -> Result<()> {
    let (control, root) = stream_pair();
    let member: Member = serde_json::from_value(json!({
        "id":"reader","name":"Reader","prompt":"check","direct":true
    }))?;
    let first = root.assistant("first", &member);
    let second = root.assistant("second", &member);
    let mut display = ChatBatch::default();
    let delta = |stream: &ChatStream, text: &str| {
        stream.record(
            "message_update",
            &json!({"assistantMessageEvent":{"type":"text_delta","delta":text}}),
        );
    };
    first.begin_run();
    delta(&first, "one");
    display.apply(control.drain().unwrap());
    second.begin_run();
    delta(&second, "two");
    delta(&first, "!");
    display.apply(control.drain().unwrap());
    assert_eq!(display.assistants[0].batch.text, "one!");
    assert_eq!(display.assistants[1].batch.text, "two");
    first.settled("completed".into(), Some("confirmed"));
    delta(&second, "?");
    display.apply(control.drain().unwrap());
    assert_eq!(display.assistants[0].batch.text, "confirmed");
    assert_eq!(display.assistants[1].batch.text, "two?");
    for phase in ["failed", "cancelled"] {
        second.begin_run();
        delta(&second, "unconfirmed");
        second.settled(phase.into(), None);
        display.apply(control.drain().unwrap());
        assert_eq!(display.assistants.len(), 2);
        assert_eq!(display.assistants[0].batch.text, "confirmed");
        assert!(display.assistants[1].batch.text.is_empty());
        assert_eq!(display.assistants[1].batch.phase.as_deref(), Some(phase));
    }
    Ok(())
}

#[test]
fn invited_streams_keep_each_committed_reply_in_serial_and_parallel_waves() -> Result<()> {
    for limit in [1, 2] {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().canonicalize()?;
        let chat = live_chat(
            &repo,
            r#"#!/usr/bin/env python3
import json, sys
def send(**fields): print(json.dumps(fields), flush=True)
def reply(**data): send(type='response', id=json.loads(input())['id'], success=True, data=data)
session = sys.argv[sys.argv.index('--session')+1]
source = json.loads(open(session).readline())['id']
reply(sessionFile=session,sessionId=source,model=dict(provider='fixture',id='test'))
reply(commands=[dict(name='orbita-protocol',source='extension')])
reply(disposition='started')
send(type='message_update',usage={},assistantMessageEvent=dict(type='text_delta',delta='partial'))
send(type='message_end',message=dict(role='assistant',stopReason='stop',content=[dict(type='text',text=source)]))
send(type='agent_settled',aborted=False)
"#,
        )?;
        let path = repo.join(".loop.toml");
        fs::write(
            &path,
            format!("{}host_work_limit={limit}\n", fs::read_to_string(&path)?),
        )?;
        let role = json!({"prompt":"check","tools":{"read":""}});
        let snapshot = crate::workflow::config::inline(
            Path::new("team.json"),
            &json!({"name":"Pair","entry":"one","roles":{"one":role,"two":role}}).to_string(),
        )?;
        let ids = ["one".to_owned(), "two".to_owned()];
        let initial = chat.save_team(None, Some(Team::select(&snapshot, &ids, None)?))?;
        let (control, stream) = stream_pair();
        let view = chat.invite(
            string(&initial, "thread_id")?,
            None,
            "check",
            &ids,
            InvitationContext {
                team_digest: string(&initial["team"], "digest")?,
                model: None,
            },
            Some(stream),
        )?;
        let mut display = ChatBatch::default();
        display.apply(control.drain().unwrap());
        assert!(display.text.is_empty());
        assert_eq!(display.assistants.len(), 2);
        assert_eq!(view["messages"].as_array().unwrap().len(), 3);
        for id in ids {
            let item = display
                .assistants
                .iter()
                .find(|item| item.role == id)
                .unwrap();
            assert_eq!(item.batch.phase.as_deref(), Some("completed"), "{view}");
            assert_eq!(item.batch.text, item.thread);
            assert!(
                view["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["text"] == item.thread && m["task"]["role"] == id)
            );
        }
        assert!(control.drain().is_none());
    }
    Ok(())
}

#[test]
fn public_progress_and_plan_reopen_on_the_settled_reply() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let chat = live_chat(
        &repo,
        r#"#!/usr/bin/env python3
import json, os, sys
def send(**fields): print(json.dumps(fields), flush=True)
def reply(**data): send(type='response', id=json.loads(input())['id'], success=True, data=data)
session = sys.argv[sys.argv.index('--session')+1]
reply(sessionFile=session, sessionId=json.loads(open(session).readline())['id'], model=dict(provider='fixture',id='test'))
reply(commands=[dict(name='orbita-protocol',source='extension')])
reply(disposition='started')
send(type='message_end', message=dict(role='assistant',stopReason='toolUse',
    content=[dict(type='text',text='Checking'),dict(type='thinking',thinking='private')]))
args = dict(plan=[dict(step='Check',status='in_progress')])
send(type='tool_execution_start',toolName='update_plan',toolCallId='a',args=args)
token = json.load(open(os.environ['ORBITA_CONTEXT']))['token']
send(type='extension_ui_request',id='r',method='input',title='orbita:workflow:'+token,
     placeholder=json.dumps(dict(name='update_plan',call_id='a',args=args)))
assert json.loads(json.loads(input())['value'])['plan'] == args['plan']
send(type='tool_execution_end',toolName='update_plan',toolCallId='a',isError=False,
    result=dict(content=[dict(type='text',text='private')]))
send(type='message_end',message=dict(role='assistant',stopReason='stop',content=[dict(type='text',text='Done')]))
send(type='agent_settled',aborted=False)
"#,
    )?;
    let (_, stream) = stream_pair();
    let result = chat.turn_inner(None, None, Some("check"), None, false, Some(stream))?;
    drop(chat);
    let id = string(&result, "thread_id")?;
    let reopened = source_history_in(&repo, &repo.join("home"), id, id)?;
    assert_eq!(reopened["messages"][1]["text"], "Done");
    assert_eq!(reopened["work"], result["work"]);
    let work = &reopened["work"]["1"];
    assert_eq!(work["progress"], "Checking");
    let tools = work["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(
        tools[0]["plan"],
        json!([{"step":"Check","status":"in_progress"}])
    );
    assert_eq!(tools[0]["accepted"], true);
    assert_eq!(tools[0]["output_bytes"], 7);
    assert!(!work.to_string().contains("private"));
    Ok(())
}

#[test]
fn live_chat_batches_public_deltas_and_aborts_only_its_pi() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let chat = live_chat(&repo, include_str!("live_fixture.py"))?;
    let (control, stream) = stream_pair();
    let (other, _unused) = stream_pair();
    std::thread::scope(|scope| -> Result<()> {
        let worker =
            scope.spawn(|| chat.turn_inner(None, None, Some("test"), None, false, Some(stream)));
        let start = Instant::now();
        let mut text = String::new();
        while start.elapsed() < Duration::from_secs(3) && !worker.is_finished() {
            if let Some(batch) = control.drain() {
                text.push_str(&batch.text);
                if text.ends_with('!') {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        other.stop();
        assert!(!worker.is_finished(), "Pi exited before stop");
        control.stop();
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(text, "你好!");
        assert!(format!("{error:#}").contains("interrupted"), "{error:#}");
        assert!(start.elapsed() < Duration::from_secs(4));
        Ok(())
    })
}
