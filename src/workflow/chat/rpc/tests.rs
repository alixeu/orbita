use super::*;
use std::os::unix::fs::PermissionsExt;

const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path

def arg(key): return sys.argv[sys.argv.index(key)+1]
def send(**event): print(json.dumps(event), flush=True)
def read(kind):
    frame = json.loads(input())
    assert frame['type'] == kind, frame
    return frame
def response(name, **data): send(type='response', id=name, success=True, data=data)
def reply(text, reason='stop'):
    send(type='message_end',message=dict(role='assistant',stopReason=reason,
        content=[dict(type='thinking',thinking='private'),dict(type='text',text=text)],
        usage=dict(input=4,output=2,cacheRead=1,cacheWrite=0,totalTokens=7,cost=dict(total=0.5))))

repo = Path.cwd()
mode = Path('mode').read_text()
context = json.loads(Path(os.environ['ORBITA_CONTEXT']).read_text())
assert context['agent_chat'] and context['root'] == str(repo) and 'task_id' not in context
assert context['workflow_tools'][0]['name'] == 'update_plan'
scoped = mode.startswith('role-')
if scoped:
    assert 'Check citations' in context['chat_role_prompt']
    active = {'read','codemode','update_plan'}
    assert set(context['role_active_tools']) == set(arg('--tools').split(',')) == active
    assert [t['name'] for t in context['workflow_tools']] == ['update_plan']
    assert {'--no-extensions', '--no-mcp'} <= set(sys.argv)
    assert arg('--model') == 'fixture/member' and arg('--thinking') == 'low'
elif mode in ('first', 'resume'):
    role = context['chat_role_prompt']
    assert 'digit_check' in role and 'Digit counter' in role
    assert role.endswith('./instructions.md\n`${literal}`\n')
    assert not {'--system-prompt', '--append-system-prompt'}.intersection(sys.argv)
    assert all('instructions.md' not in arg for arg in sys.argv)
else:
    assert 'chat_role_prompt' not in context
assert 'codemode' not in context and Path(os.environ['TMPDIR']) == Path(arg('--extension')).parent
assert context['max_tool_calls'] == 8
if not scoped: assert 'orbita-protocol' in Path(arg('--extension')).read_text()
assert arg('--mode') == 'rpc' and os.environ['PI_CODING_AGENT_DIR'] == str(Path(__file__).parent / 'profile')
if not scoped: assert not set(sys.argv).intersection(['--no-skills','--no-mcp','--no-extensions','--no-builtin-tools','--approve'])
assert '--no-approve' not in sys.argv
if not scoped: assert set(arg('--tools').split(',')) == {'+read','+write','+edit','+bash','+grep','+find','+ls','+codemode','+update_plan','+delegate_task','-tool_search'}
assert not set(context).intersection(['workflow_visible_tools','file_access','write_paths','direct_guard'])
assert 'ORBITA_TELEGRAM_TOKEN' not in os.environ
session = Path(arg('--session'))
assert session.parent.parent.resolve() == repo
if session.exists():
    assert json.loads(session.read_text().splitlines()[0])['id'] == 'session1'
    assert mode != 'resume' or 'first' in session.read_text()
else:
    session.write_text(json.dumps(dict(type='session',id='session1',cwd=str(repo)))+'\n')
Path('pid').write_text(str(os.getpid()))
read('get_state'); read('get_commands')
response('get_commands', commands=[] if mode == 'missing' else [dict(name='orbita-protocol',source='extension')])
response('get_state',sessionFile=str(session), sessionId='wrong' if mode=='stale' else 'session1',
         thinkingLevel='high' if mode in ('first','role-level') else 'low' if scoped else None,
         model=dict(provider='fixture',id='wrong' if mode=='model' else arg('--model').split('/')[1]))
if mode in ('stale','model','missing','role-level'):
    input(); Path('leak').touch(); sys.exit(1)
prompt = read('prompt')
assert prompt['message'] == mode
with session.open('a') as f: print(json.dumps(dict(type='message',text=mode)),file=f)
response('prompt', disposition='queued' if mode=='queued' else 'started')
if scoped:
    def permit(name, ident, **parent):
        send(type='tool_execution_start', toolName=name, toolCallId=ident, args={}, **parent)
        send(type='extension_ui_request', id=ident, method='input', title='orbita:hook_budget:'+context['token'],
             placeholder=json.dumps(dict(name=name, call_id=ident)))
        assert read('extension_ui_response')['value']=='allowed'
    if mode == 'role-denied': permit('bash','outer')
    permit('codemode','script')
    permit('delegate_task' if mode == 'role-nested' else 'read','child',parentToolCallId='script')
    send(type='tool_execution_end',toolName='read',toolCallId='child',parentToolCallId='script',isError=False)
    send(type='tool_execution_end',toolName='codemode',toolCallId='script',isError=False)
if mode in ('idle','cancel'):
    Path('ready').touch()
    while True:
        send(type='extension_ui_request',method='notify',id='noise')
        time.sleep(.02)
if mode in ('nested-action','orphan-read','wrong-parent','early-end'):
    if mode != 'orphan-read':
        send(type='tool_execution_start',toolName='codemode',toolCallId='script',args={})
    name = 'update_plan' if mode == 'nested-action' else 'read'
    send(type='tool_execution_start',toolName=name,toolCallId='nested',parentToolCallId='script',args={})
    if mode == 'early-end':
        send(type='tool_execution_end',toolName='codemode',toolCallId='script',isError=False)
    send(type='tool_execution_end',toolName=name,toolCallId='nested',parentToolCallId='other',isError=False)
    if mode != 'orphan-read':
        send(type='tool_execution_end',toolName='codemode',toolCallId='script',isError=False)
if mode.startswith('dispatch'):
    reply('', 'toolUse')
    nested = mode.startswith('dispatch-nested')
    args = dict(task='work')
    if mode.startswith('dispatch-repair'):
        args['mode']='yield'
        send(type='tool_execution_start',toolName='delegate_task',toolCallId='bad',args=args)
        send(type='extension_ui_request',id='bad',method='input',title='orbita:workflow:'+context['token'],
             placeholder=json.dumps(dict(name='delegate_task',args=args,call_id='bad')))
        assert read('extension_ui_response')['id']=='bad'
        send(type='tool_execution_end',toolName='delegate_task',toolCallId='bad',isError=True)
        reply('', 'toolUse')
    parent = dict(parentToolCallId='script') if nested else {}
    if nested: send(type='tool_execution_start',toolName='codemode',toolCallId='script',args={})
    send(type='tool_execution_start',toolName='delegate_task',toolCallId='op1',args=args,**parent)
    if mode not in ('dispatch-forged','dispatch-nested-forged'):
        send(type='extension_ui_request',id='req',method='input',title='orbita:workflow:'+context['token'],
             placeholder=json.dumps(dict(name='delegate_task',args=args,call_id='op1')))
        assert read('extension_ui_response')['id']=='req'
    if mode != 'dispatch-open':
        send(type='tool_execution_end',toolName='delegate_task',toolCallId='op1',isError=mode=='dispatch-error',**parent)
    if nested: send(type='tool_execution_end',toolName='codemode',toolCallId='script',isError=mode=='dispatch-nested-error')
    if mode in ('dispatch-empty','dispatch-result','dispatch-result-error'):
        send(type='message_start',message=dict(role='toolResult'))
        send(type='message_end',message=dict(role='toolResult',toolName='delegate_task',
             toolCallId='op1',isError=mode=='dispatch-result-error'))
    if mode == 'dispatch-retry': send(type='agent_end',willRetry=True)
    if mode == 'dispatch-interrupted': send(type='message_start',message=dict(role='assistant'))
    if mode == 'dispatch-incomplete': reply('', 'length')
    if mode == 'dispatch-provider': reply('', 'error')
    if mode == 'dispatch-empty':
        send(type='turn_start')
        reply('  ')
    send(type='agent_settled',aborted=mode=='dispatch-abort')
    sys.exit()
if mode in ('first','waiting','token','wrong-call','plan-only','wrong-args','missing-args',
            'missing-call-args','ended','late','late-start','no-start'):
    reply('premature')
    args = dict(plan=[])
    start = dict(type='tool_execution_start',toolName='update_plan',toolCallId='op1')
    if mode != 'missing-args': start['args'] = dict(plan=[dict(step='other')]) if mode=='wrong-args' else args
    if mode == 'late-start': send(type='turn_end')
    if mode != 'no-start': send(**start)
    if mode == 'ended': send(type='tool_execution_end',toolName='update_plan',toolCallId='op1',isError=False)
    if mode == 'late': send(type='agent_end')
    token = 'wrong' if mode=='token' else context['token']
    call = dict(name='update_plan',call_id='unknown' if mode=='wrong-call' else 'op1',session_id='forged',model='forged')
    if mode != 'missing-call-args': call['args'] = args
    send(type='extension_ui_request',id='req',method='input',title='orbita:workflow:'+token,
        placeholder=json.dumps(call))
    answer=read('extension_ui_response')
    assert answer['id']=='req' and json.loads(answer['value'])==dict(version=2)
    send(type='tool_execution_end',toolName='update_plan',toolCallId='op1',isError=False)
    if mode=='plan-only':
        send(type='agent_settled',aborted=False)
        sys.exit()
    reply('will retry')
    send(type='agent_end', willRetry=True)
    send(type='auto_retry_start')
    send(type='extension_ui_request',id='permission',method='confirm')
    assert read('extension_ui_response')['cancelled'] is True
reply('' if mode=='empty' else 'done','length' if mode=='length' else 'stop')
if mode=='context-route':
    send(type='extension_ui_request',id='context',method='input',
         title='orbita:context_usage:'+context['token'],
         placeholder=json.dumps(dict(tokens=123,contextWindow=4096)))
    Path('context-answer').write_text(json.dumps(read('extension_ui_response')))
if mode=='retry': send(type='agent_end',willRetry=True)
if mode!='end': send(type='agent_settled', aborted=mode=='aborted')
if mode=='crash': sys.exit(9)
if scoped or mode in ('first', 'resume', 'stats-stale', 'stats-file', 'stats-stall'):
    assert read('get_session_stats') == dict(type='get_session_stats',id='get_session_stats')
    if mode=='stats-stall': time.sleep(20)
    response('get_session_stats', sessionId='wrong' if mode=='stats-stale' else 'session1',
             sessionFile='wrong' if mode=='stats-file' else str(session),
             contextUsage=dict(tokens=None if mode=='resume' else 123,contextWindow=4096),
             tokens=dict(total=9876), extra='private')
    assert not sys.stdin.read()
"#;

fn project() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    assert!(settings(&root)?.is_none());
    let fake = root.join("pi");
    fs::write(&fake, FAKE)?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
    fs::write(
        root.join(".loop.toml"),
        format!(
            "[pi]\nbinary='{}'\nmodel='fixture/project'\nprofile='{}'\n[run]\npi_idle_timeout=4\nmax_tool_calls=8\nhost_work_limit=1\ntask_session_limit=7\ntask_token_limit=1234\n",
            fake.display(),
            root.join("profile").display()
        ),
    )?;
    Ok(dir)
}

fn invoke(
    repo: &Path,
    mode: &str,
    callback: &mut dyn FnMut(&Value) -> Result<Value>,
) -> Result<Value> {
    checked(repo, mode, callback, &mut |_| Ok(()))
}

fn checked(
    repo: &Path,
    mode: &str,
    callback: &mut dyn FnMut(&Value) -> Result<Value>,
    checkpoint: &mut dyn FnMut(bool) -> Result<()>,
) -> Result<Value> {
    fs::write(repo.join("mode"), mode)?;
    let schema =
        json!({"name":"update_plan","description":"Update","parameters":{"type":"object"}});
    let member = matches!(mode, "first" | "resume").then(|| super::super::Member {
        id: "digit_check".into(),
        name: "Digit counter".into(),
        description: None,
        direct: false,
        tools: None,
        model: None,
        thinking: None,
        prompt: "./instructions.md\n`${literal}`\n".into(),
    });
    run_chat(
        repo,
        Session {
            file: &repo.join("sessions/chat.jsonl"),
            expected_id: None,
            member: member.as_ref(),
        },
        (mode == "resume").then_some("fixture/override"),
        mode,
        &[schema, json!({"name":"delegate_task"})],
        callback,
        checkpoint,
    )
}

#[test]
fn context_usage_route_remains_unavailable_to_ordinary_chat() -> Result<()> {
    let dir = project()?;
    let repo = dir.path();
    let result = invoke(repo, "context-route", &mut |_| Ok(json!({"version":2})))?;
    assert_eq!(result["text"], "done");
    let response: Value = serde_json::from_slice(&fs::read(repo.join("context-answer"))?)?;
    assert_eq!(response["cancelled"], true);
    assert!(response["value"].is_null());
    Ok(())
}

#[test]
fn role_permissions_and_verified_model_survive_resume() -> Result<()> {
    let dir = project()?;
    let repo = dir.path();
    let config = repo.join(".loop.toml");
    fs::write(
        &config,
        format!(
            "{}\n[pi.agents.review]\nmodel='fixture/member'\nthinking='high'\n",
            fs::read_to_string(&config)?
        ),
    )?;
    let member = super::super::Member {
        id: "expert".into(),
        name: "Expert".into(),
        description: None,
        prompt: "Check sources.".into(),
        direct: true,
        tools: Some(json!({"read":"Check citations", "delegate_task":""})),
        model: Some("review".into()),
        thinking: Some("low".into()),
    };
    let file = repo.join("sessions/chat.jsonl");
    let invoke = |mode: &str| {
        fs::write(repo.join("mode"), mode)?;
        run_chat(
            repo,
            Session {
                file: &file,
                expected_id: file.exists().then_some("session1"),
                member: Some(&member),
            },
            Some("fixture/parent"),
            mode,
            &[
                json!({"name":"update_plan"}),
                json!({"name":"delegate_task"}),
                json!({"name":"thread_read"}),
            ],
            &mut |_| panic!("unauthorized dispatch"),
            &mut |_| Ok(()),
        )
    };
    let reply = invoke("role-first")?;
    assert_eq!(reply["model"], "fixture/member");
    assert_eq!(reply["thinking"], "low");
    assert_eq!(reply["completed_tools"][0]["parent"], "script");
    for (mode, reason) in [
        ("role-denied", "bash"),
        ("role-nested", "delegate_task"),
        ("role-level", "thinking level"),
    ] {
        let err = invoke(mode).unwrap_err();
        assert!(format!("{err:#}").contains(reason), "{err:#}");
    }
    assert!(!repo.join("leak").exists());
    Ok(())
}

#[test]
fn subdirectory_inherits_pi_and_limits_without_moving_the_session() -> Result<()> {
    let dir = project()?;
    let root = dir.path().canonicalize()?;
    crate::test_support::init_repo(&root)?;
    let sub = root.join("src");
    fs::create_dir(&sub)?;
    let project_config = root.join(".loop.toml");
    fs::write(
        &project_config,
        format!(
            "{}\n[pi.agents.default]\nmodel='fixture/role'\n[checks]\nunknown=false\n",
            fs::read_to_string(&project_config)?
        ),
    )?;
    let config = settings(&sub)?.context("Missing Pi settings in Git subdirectory")?;
    assert_eq!(
        config.agent("default").model.as_deref(),
        Some("fixture/project")
    );
    assert_eq!(config.scheduling.host_work_limit, 1);
    assert_eq!(config.task_session_limit, 7);
    assert_eq!(config.pi_idle_timeout, 4);
    assert_eq!(config.max_tool_calls, 8);
    assert_eq!(config.task_token_limit, 1234);
    let first = invoke(&sub, "first", &mut |_| Ok(json!({"version":2})))?;
    assert_eq!(first["model"], "fixture/project");
    let session = sub.join("sessions/chat.jsonl");
    assert_eq!(
        previous_session(&sub, &session)?.as_deref(),
        Some("session1")
    );
    assert!(previous_session(&root, &session).is_err());
    let resumed = invoke(&sub, "resume", &mut |_| unreachable!())?;
    assert_eq!(resumed["session_id"], first["session_id"]);
    assert_eq!(resumed["model"], "fixture/override");
    assert!(!root.join("sessions").exists());
    Ok(())
}

#[test]
fn subdirectory_prefers_local_config_and_rejects_symlinks() -> Result<()> {
    let dir = project()?;
    let root = dir.path().canonicalize()?;
    crate::test_support::init_repo(&root)?;
    let sub = root.join("src");
    fs::create_dir(&sub)?;
    let local = sub.join(".loop.toml");
    fs::write(&local, "[pi]\nmodel='fixture/local'\n")?;
    let config = settings(&sub)?.unwrap();
    assert_eq!(
        config.agent("default").model.as_deref(),
        Some("fixture/local")
    );
    assert_eq!(config.task_token_limit, 0);
    fs::write(&local, "[invalid")?;
    assert!(settings(&sub).is_err());
    fs::remove_file(&local)?;
    let main = root.join(".loop.toml");
    std::os::unix::fs::symlink(&main, &local)?;
    assert!(settings(&sub).is_err());
    fs::remove_file(&local)?;
    fs::rename(&main, root.join("config"))?;
    std::os::unix::fs::symlink("config", main)?;
    assert!(settings(&sub).is_err());
    Ok(())
}

#[test]
fn chat_settings_are_optional_even_without_a_git_executable() -> Result<()> {
    crate::test_support::with_tools(std::thread::current().name().unwrap(), &[], false, |root| {
        assert!(settings(root)?.is_none());
        Ok(())
    })
}

#[test]
fn subdirectory_ignores_unrelated_ancestors_and_linked_checkouts() -> Result<()> {
    let dir = project()?;
    let root = dir.path().canonicalize()?;
    let nested = root.join("nested");
    let sub = nested.join("src");
    fs::create_dir_all(&sub)?;
    assert!(settings(&sub)?.is_none()); // No Git checkout.
    crate::test_support::init_repo(&root)?;
    crate::test_support::init_repo(&nested)?;
    assert!(settings(&sub)?.is_none()); // Nested checkout has no config.
    crate::workspace::git_text(&root, &["commit", "--allow-empty", "-qm", "baseline"])?;
    crate::workspace::git_text(&root, &["worktree", "add", "-b", "linked", "linked"])?;
    let linked = root.join("linked");
    fs::copy(root.join(".loop.toml"), linked.join(".loop.toml"))?;
    fs::create_dir(linked.join("src"))?;
    assert!(settings(&linked.join("src"))?.is_none());
    Ok(())
}

#[test]
fn project_defaults_resume_tool_bridge_and_settled_retry() -> Result<()> {
    let dir = project()?;
    let config = settings(dir.path())?.unwrap();
    assert_eq!(config.scheduling.host_work_limit, 1);
    assert_eq!(config.task_session_limit, 7);
    assert_eq!(config.task_token_limit, 1234);
    let mut calls = vec![];
    let first = invoke(dir.path(), "first", &mut |call| {
        calls.push(call.clone());
        Ok(json!({"version":2}))
    })?;
    assert_eq!(
        calls,
        [
            json!({"name":"update_plan","args":{"plan":[]},"call_id":"op1","session_id":"session1","model":"fixture/project","parentToolCallId":null})
        ]
    );
    assert_eq!(first["model"], "fixture/project");
    assert_eq!(first["thinking"], "high");
    assert!(!first.to_string().contains("private"));
    assert_eq!(first["text"], "done");
    assert_eq!(first["usage"]["totalTokens"], 21);
    assert_eq!(first["usage"]["contextTokens"], 123);
    assert_eq!(first["usage"]["contextWindow"], 4096);
    assert_eq!(first["usage"]["cost"]["total"], 1.5);
    let second = invoke(dir.path(), "resume", &mut |_| unreachable!())?;
    assert_eq!(second["session_id"], "session1");
    assert_eq!(second["model"], "fixture/override");
    assert!(second["thinking"].is_null());
    assert_eq!(second["usage"]["total"], 7);
    assert!(second["usage"]["contextTokens"].is_null());
    assert_eq!(second["usage"]["contextWindow"], 4096);
    Ok(())
}

#[test]
fn unresponsive_session_stats_do_not_block_a_settled_reply() -> Result<()> {
    let dir = project()?;
    let reply = invoke(dir.path(), "stats-stall", &mut |_| unreachable!())?;
    assert_eq!(reply["text"], "done");
    assert!(reply["usage"]["contextTokens"].is_null());
    assert_reaped(dir.path())
}

#[test]
fn only_a_confirmed_delegation_can_settle_without_text() -> Result<()> {
    let dir = project()?;
    let receipt = json!({"task_id":crate::id(),"thread_id":crate::id(),"status":"pending"});
    for (mode, accepted) in [("dispatch-repair", true), ("dispatch-repair-replay", false)] {
        let result = invoke(dir.path(), mode, &mut |call| {
            if call["call_id"] == "bad" {
                return Ok(json!({"error":"Unknown reference."}));
            }
            Ok(crate::patch(&receipt, json!({"should_yield":accepted})))
        });
        if accepted {
            assert_eq!(result?["text"], "");
        } else {
            assert!(result.unwrap_err().to_string().contains("complete final"));
        }
    }
    for mode in [
        "dispatch",
        "dispatch-result",
        "dispatch-empty",
        "dispatch-nested",
    ] {
        let result = invoke(dir.path(), mode, &mut |call| {
            assert_eq!(call["name"], "delegate_task");
            Ok(receipt.clone())
        })?;
        assert_eq!(result["text"], "");
        assert_eq!(
            result["usage"]["total"],
            if mode == "dispatch-empty" { 14 } else { 7 }
        );
    }
    for (mode, value, expected) in [
        ("empty", Value::Null, "complete final"),
        ("plan-only", json!({"version":2}), "complete final"),
        ("dispatch-forged", Value::Null, "complete final"),
        ("dispatch-nested-forged", Value::Null, "complete final"),
        ("dispatch-nested-error", receipt.clone(), "complete final"),
        (
            "dispatch",
            crate::patch(&receipt, json!({"error":"denied"})),
            "complete final",
        ),
        (
            "dispatch",
            crate::patch(&receipt, json!({"status":"failed"})),
            "complete final",
        ),
        ("dispatch", json!({"status":"pending"}), "complete final"),
        ("dispatch-error", receipt.clone(), "complete final"),
        ("dispatch-result-error", receipt.clone(), "complete final"),
        ("dispatch-retry", receipt.clone(), "complete final"),
        ("dispatch-interrupted", receipt.clone(), "complete final"),
        ("dispatch-provider", receipt.clone(), "provider failed"),
        ("dispatch-incomplete", receipt.clone(), "incomplete"),
        ("dispatch-abort", receipt.clone(), "clean settlement"),
        ("dispatch-open", receipt, "clean settlement"),
    ] {
        let err = invoke(dir.path(), mode, &mut |_| Ok(value.clone())).unwrap_err();
        assert!(err.to_string().contains(expected), "{mode}: {err:#}");
    }
    Ok(())
}

#[test]
fn cancellation_before_registration_prevents_pi_start() -> Result<()> {
    let dir = project()?;
    let repo = dir.path();
    let session = repo.join("sessions/chat.jsonl");
    for before in [true, false] {
        if before {
            cancel(&session);
        }
        let err = checked(
            repo,
            "cancelled-before-start",
            &mut |_| unreachable!(),
            &mut |accepted| {
                assert!(!accepted);
                ensure!(!before, "Stale or cancelled chat run.");
                // Cancellation racing the ownership check must see the registered flag.
                cancel(&session);
                Ok(())
            },
        )
        .unwrap_err();
        let expected = if before { "cancelled" } else { "interrupted" };
        assert!(err.to_string().contains(expected), "{err:#}");
        assert!(!repo.join("pid").exists());
        assert!(!session.exists());
    }
    let mut checkpoints = vec![];
    for mode in ["queued", "again"] {
        let result = checked(repo, mode, &mut |_| unreachable!(), &mut |accepted| {
            checkpoints.push(accepted);
            Ok(())
        });
        if mode == "queued" {
            assert!(result.unwrap_err().to_string().contains("did not start"));
        } else {
            assert_eq!(result?["text"], "done");
        }
    }
    assert_eq!(checkpoints, [false, false, true]);
    Ok(())
}

#[test]
fn only_schema_coercions_can_change_tool_arguments() {
    let schemas = crate::workflow::tools::chat_schemas();
    let matches = |name: &str, raw: Value, actual: Value| {
        let tool = schemas.iter().find(|s| s["name"] == name).unwrap();
        crate::workflow::tools::arguments_match(&raw, &actual, &tool["parameters"])
    };
    for (value, text) in [
        (json!(true), "true"),
        (json!(false), "false"),
        (json!(42), "42"),
    ] {
        assert!(matches(
            "thread_list",
            json!({"query":value}),
            json!({"query":text})
        ));
        assert!(!matches(
            "thread_list",
            json!({"query":value}),
            json!({"query":"other"})
        ));
    }
    let question = json!({"header":"Select", "question":"Which?", "multiSelect":"false",
        "options":[{"label":"A"},{"label":"B"}]});
    let typed = crate::patch(&question, json!({"multiSelect":false}));
    assert!(matches(
        "request_decision",
        json!({"questions":question}),
        json!({"questions":[typed]})
    ));
    assert!(!matches(
        "request_decision",
        json!({"questions":[question]}),
        json!({"questions":[crate::patch(&typed,json!({"multiSelect":true}))]})
    ));
    let read =
        json!({"thread_id":"root","view":"messages","limit":"2","version":"07","offset":null});
    let typed = json!({"thread_id":"root","view":"messages","limit":2,"version":"07"});
    assert!(matches("thread_read", read.clone(), typed.clone()));
    for change in [
        json!({"thread_id":"parent"}),
        json!({"limit":1}),
        json!({"version":7}),
        json!({"message_id":"extra"}),
    ] {
        assert!(!matches(
            "thread_read",
            read.clone(),
            crate::patch(&typed, change)
        ));
    }
    assert!(!matches(
        "task_cancel",
        json!({"task_id":"a","reason":"x"}),
        json!({"task_id":"b","reason":"x"})
    ));
}

#[test]
fn rejects_wrong_identity_unauthenticated_calls_and_unclean_turns() -> Result<()> {
    let dir = project()?;
    for (mode, expected) in [
        ("missing", "extension"),
        ("model", "instead of"),
        ("stale", "requested session"),
        ("stats-stale", "session stats"),
        ("stats-file", "session stats"),
        ("token", "Unexpected Pi tool"),
        ("wrong-call", "Invalid Pi tool call"),
        ("wrong-args", "Invalid Pi tool call"),
        ("missing-args", "Invalid Pi tool call"),
        ("missing-call-args", "Invalid Pi tool call"),
        ("ended", "Invalid Pi tool call"),
        ("late", "Invalid Pi tool call"),
        ("late-start", "Invalid Pi tool call"),
        ("no-start", "Invalid Pi tool call"),
        ("nested-action", "Unmatched Pi tool result"),
        ("orphan-read", "Invalid nested"),
        ("wrong-parent", "Unmatched Pi tool result"),
        ("early-end", "active nested calls"),
        ("queued", "did not start"),
        ("end", "without settling"),
        ("aborted", "clean settlement"),
        ("retry", "complete final"),
        ("length", "incomplete"),
        ("crash", "abnormally"),
    ] {
        let err = invoke(dir.path(), mode, &mut |_| unreachable!()).unwrap_err();
        assert!(err.to_string().contains(expected), "{mode}: {err:#}");
        assert!(!dir.path().join("leak").exists());
    }
    Ok(())
}

fn assert_reaped(repo: &Path) -> Result<()> {
    let pid = fs::read_to_string(repo.join("pid"))?.parse::<i32>()?;
    // SAFETY: signal 0 is a liveness probe and sends no signal.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    Ok(())
}

#[test]
fn waiting_and_idle_noise_release_the_process_group() -> Result<()> {
    let dir = project()?;
    let repo = dir.path();
    let answer = invoke(repo, "waiting", &mut |_| {
        Ok(
            json!({"waiting":true,"request_id":"question","model":"wrong","session_id":"wrong","usage":{"total":999}}),
        )
    })?;
    assert_eq!(answer["waiting"], true);
    assert_eq!(answer["request_id"], "question");
    assert_eq!(answer["session_id"], "session1");
    assert_eq!(answer["model"], "fixture/project");
    assert_eq!(answer["usage"]["totalTokens"], 7);
    assert_eq!(answer["usage"]["total"], 7);
    assert_eq!(answer["usage"]["reported_messages"], 1);
    assert!(answer.get("text").is_none());
    assert_reaped(repo)?;
    let path = repo.join(".loop.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)?
            .replace("pi_idle_timeout=4", "pi_idle_timeout=1\nstep_timeout=3"),
    )?;
    let err = invoke(repo, "idle", &mut |_| unreachable!()).unwrap_err();
    assert!(err.to_string().contains("idle timeout"), "{err:#}");
    assert_reaped(repo)
}

#[test]
fn cancellation_is_scoped_to_the_active_session() -> Result<()> {
    let dir = project()?;
    let repo = dir.path();
    std::thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| invoke(repo, "cancel", &mut |_| unreachable!()));
        // The transport has its own bounded idle timeout. The initial binary
        // digest can be expensive on debug builds before the peer even starts.
        while !repo.join("ready").exists() && !worker.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel(&repo.join("sessions/other.jsonl"));
        std::thread::sleep(Duration::from_millis(150));
        assert!(!worker.is_finished());
        cancel(&repo.join("sessions/chat.jsonl"));
        let err = worker.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("interrupted"), "{err:#}");
        Ok(())
    })?;
    assert_reaped(repo)?;
    assert_eq!(
        invoke(repo, "again", &mut |_| unreachable!())?["text"],
        "done"
    );
    Ok(())
}
