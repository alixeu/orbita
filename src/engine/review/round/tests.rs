use super::*;
use crate::test_support::{init_repo, write_script};
use std::fs;
use tempfile::{TempDir, tempdir};

// The fixture runs through the actual Pi handshake and operation authentication.
// Fail a turn after sending a finding to exercise the restart boundary.
const MOCK: &str = r#"#!/usr/bin/env python3
import json,sys,os,uuid,pathlib
if '--version' in sys.argv:
    print('1.6.1'); sys.exit()
def emit(**data): print(json.dumps(data),flush=True)
ctx=json.load(open(os.environ['ORBITA_CONTEXT']))
ops={op['name']:op['parameters'] for op in ctx['operations']}
path=pathlib.Path(sys.argv[sys.argv.index('--session')+1]); path.touch()
sid=str(uuid.uuid4())
def action(name,**args):
    cid=str(uuid.uuid4()); assert name in ops, name
    emit(type='tool_execution_start',toolCallId=cid,toolName=name,args=args)
    emit(type='tool_execution_end',toolCallId=cid,toolName=name,isError=False,result={'details':{'token':ctx['token'],'operation':{'name':name,'args':args}}})
for raw in sys.stdin:
    frame=json.loads(raw); key=frame.get('id')
    state={'sessionFile':str(path),'sessionId':sid,'thinkingLevel':sys.argv[sys.argv.index('--thinking')+1] if '--thinking' in sys.argv else 'medium','model':{'provider':'fixture','id':'offline'}}
    data={'get_state':state,'get_commands':{'commands':[{'name':'orbita-protocol','source':'extension'}]},'get_available_thinking_levels':{'levels':['low','medium','high','max']}}.get(key,{'disposition':'started'})
    emit(type='response',id=key,success=True,data=data)
    if key!='prompt': continue
    emit(type='agent_start')
    prompt=frame['message']
    assert open('answer.txt').read().strip()=='42'
    history=ops.get('resolve_finding',{}).get('properties',{}).get('receipt_id',{}).get('enum',[])
    if not history: assert 'Prior failure on an empty input' not in prompt
    flag=path.parent/'interrupted'
    scoped='1 independent review for the introduction' in prompt
    if 'Try to falsify' in prompt and not scoped and not history and not flag.exists():
        flag.touch()
        action('record_finding',goal_id=1,severity='blocking',path='answer.txt',line=1,summary='Prior failure on an empty input',fix='Check the default',failing_input='empty',expected='42',actual='41',evidence='answer.txt:1')
        action('request_changes'); sys.exit(2)
    if history: assert 'Prior failure on an empty input' in prompt
    ids=ops['review_acceptance']['properties']['id']['enum']
    supplement=not scoped and 'Trace each original' in prompt and not history and 'request_review_evidence' in ops
    for goal in ids:
        state='unverified' if goal==1 and supplement else 'verified'
        action('review_acceptance',id=goal,state=state,check='unit',summary='Value checked',counterexample='41 fails',delivery='answer.txt:1')
    if supplement:
        for i in range(2): action('request_review_evidence',goal_id=1,question='Reproduce empty input')
    for prior in history: action('resolve_finding',receipt_id=prior,outcome='reject',evidence='Unit check reproduces 42 even with an empty input.',check='unit')
    action('request_changes' if supplement else 'approve_review')
    emit(type='message_end',message={'role':'assistant','provider':'fixture','model':'offline','stopReason':'stop','content':[{'type':'text','text':'Checked answer.txt against the current unit result.'}],'usage':{'input':12,'output':6,'totalTokens':18}})
    emit(type='agent_settled',aborted=False); sys.exit()
"#;

fn fixture() -> Result<(TempDir, Runtime, Task)> {
    fixture_for("Cross-module answer migration.\nReturn 42 on empty input.")
}

fn fixture_for(request: &str) -> Result<(TempDir, Runtime, Task)> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    let mock = root.join("pi");
    write_script(&mock, MOCK, 0o755)?;
    fs::write(
        root.join(".loop.toml"),
        format!(
            "[pi]\nbinary={mock:?}\n[project]\nallowed_paths=['answer.txt']\n[checks.unit]\nargv=['/usr/bin/true']\n"
        ),
    )?;
    fs::write(root.join("answer.txt"), "41\n")?;
    git_text(&root, &["add", "answer.txt"])?;
    git_text(&root, &["commit", "-qm", "baseline"])?;
    let rt = Runtime::for_test(&root)?;
    let base = rt.base()?.unwrap();
    fs::write(root.join("answer.txt"), "42\n")?;
    git_text(&root, &["add", "answer.txt"])?;
    let tree = git_text(&root, &["write-tree"])?;
    let head = git_text(
        &root,
        &["commit-tree", &tree, "-p", &base, "-m", "candidate"],
    )?;
    git_text(
        &root,
        &[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "answer.txt",
        ],
    )?;
    let task=rt.store.write(|db|{
        let task=db.add_description(request)?;
        db.test_transition(&task,"review","checks_passed",json!({"candidate":head,"checkpoint":head,"base":base,"policy":rt.settings.policy,"allowed":["answer.txt"],
            "validation":{"head":head,"base":base,"policy":rt.settings.policy,"revision":task.revision,"checks":{"unit":{"exit":0,"output":"42"}}}}),json!({}))
    })?;
    Ok((dir, rt, task))
}

#[test]
fn review_binding_distinguishes_source_and_review_inputs() -> Result<()> {
    let (_dir, _rt, mut bound) = fixture_for("Return 42")?;
    let mut digests = BTreeSet::from([binding(&bound)?]);
    for key in ["workflow_source", "review_input"] {
        bound.data[key] = json!({"candidate":"first"});
        assert!(digests.insert(binding(&bound)?));
        bound.data[key]["candidate"] = json!("replacement");
        assert!(digests.insert(binding(&bound)?));
        bound.data.as_object_mut().unwrap().remove(key);
    }
    bound.data["workflow_source"] = json!({"candidate":"first"});
    bound.data["review_input"] = json!({"candidate":"first"});
    assert!(digests.insert(binding(&bound)?));
    Ok(())
}

#[test]
fn an_approval_cannot_be_reused_after_rebinding_or_removing_the_workflow() -> Result<()> {
    let (_dir, rt, task) = fixture_for("Return 42")?;
    let approved = rt.store.write(|db| {
        let task = db.patch_task(
            &task,
            "done",
            "checked",
            json!({"review":{
            "base":task.data["base"],"head":task.data["candidate"],"policy":rt.settings.policy,
            "revision":task.revision,"verdict":"approve"}}),
            json!({}),
        )?;
        test_bound_approval(db, &task)
    })?;
    assert!(review_matches(&approved, &rt.settings.policy));
    rt.store
        .read(|db| validate_snapshot(db, &approved, &approved.data["review"]))?;
    let mut unsigned = approved.clone();
    unsigned.data["review"]
        .as_object_mut()
        .unwrap()
        .remove("binding");
    unsigned
        .data
        .as_object_mut()
        .unwrap()
        .remove("development_review_version");
    assert!(!review_matches(&unsigned, &rt.settings.policy));

    let mut rebound = approved.clone();
    let snapshot = &mut rebound.data["agent_workflow"];
    snapshot["definition"]["roles"]["developer"]["prompt"] = json!("Changed instructions.");
    snapshot["digest"] = json!(crate::orchestration::records::canonical_digest(
        &snapshot["definition"]
    ));
    rebound.data["agent_workflow_digest"] = snapshot["digest"].clone();
    crate::workflow::validate_for_task(
        &rebound.data["agent_workflow"],
        rebound.mode,
        &rt.settings,
    )?;
    assert!(!review_matches(&rebound, &rt.settings.policy));
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=? WHERE id=?",
            params![rebound.data, rebound.id],
        )?;
        assert!(validate_snapshot(db, &approved, &approved.data["review"]).is_err());
        Ok(())
    })?;
    for field in ["agent_workflow", "agent_workflow_digest"] {
        let mut unbound = approved.clone();
        unbound.data.as_object_mut().unwrap().remove(field);
        assert!(!review_matches(&unbound, &rt.settings.policy), "{field}");
    }
    Ok(())
}

#[test]
fn independent_reviews_resume_and_reconcile_failed_leads_and_supplements() -> Result<()> {
    let (_dir, rt, task) = fixture()?;
    rt.process_task(&task)?;
    let failed = rt.store.get(&task.id)?;
    assert_eq!(failed.phase, "review", "{}", failed.data);
    assert_eq!(
        rt.store
            .task_events(&task, "development_review_direction", 10)?
            .len(),
        1,
        "{}",
        failed.data
    );
    assert!(
        rt.store
            .task_events(&task, "candidate_approved", 10)?
            .is_empty()
    );
    let rt = Runtime::for_test(&rt.root)?;
    let run = rt.store.write(|db| db.start(&failed))?;
    let done = TaskRun::new(&rt, &failed, &run).review()?;
    assert_eq!(done.phase, "done", "{}", done.data);
    assert!(review_matches(&done, &rt.settings.policy));
    rt.store
        .read(|db| validate_snapshot(db, &done, &done.data["review"]))?;
    assert_eq!(done.data["goal_coverage"][0]["status"], "met");
    let mut missing = done.clone();
    missing.data["review"]
        .as_object_mut()
        .unwrap()
        .remove("binding");
    assert!(!review_matches(&missing, &rt.settings.policy));
    let review = &done.data["review"];
    let rows = review["directions"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["direction"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "goals",
            "evidence",
            "delivery",
            "supplement",
            "reconciliation"
        ]
    );
    assert_eq!(
        rows.iter()
            .map(|r| r["session"].as_str().unwrap())
            .collect::<BTreeSet<_>>()
            .len(),
        5
    );
    assert!(
        rows.iter().all(|row| row["head"] == review["head"]
            && row["evidence_digest"] == review["evidence_digest"])
    );
    assert_eq!(
        rt.store
            .task_events(&task, "development_review_direction", 10)?
            .len(),
        5
    );
    assert_eq!(
        rt.store.task_events(&task, "candidate_approved", 10)?.len(),
        1
    );
    assert_eq!(review["open_findings"], json!([]));
    assert_eq!(review["history"].as_array().unwrap().len(), 3);
    assert_eq!(review["dispositions"].as_array().unwrap().len(), 3);
    assert_eq!(done.data["goal_coverage"].as_array().unwrap().len(), 2);
    for key in [
        "operator_guidance",
        "acceptance_items",
        "children",
        "approved_design",
        "workflow_source",
        "review_input",
    ] {
        let mut stale = done.clone();
        stale.data[key] = json!(["changed"]);
        assert!(!review_matches(&stale, &rt.settings.policy), "{key}");
    }
    let mut stale = done.clone();
    stale.data["validation"]["checks"]["unit"]["output"] = json!("late evidence");
    assert!(!review_matches(&stale, &rt.settings.policy));
    let mut stale = done.clone();
    stale.data["review"]["directions"][0]["verdict"] = json!("approve");
    assert!(!review_matches(&stale, &rt.settings.policy));
    rt.store.write(|db| {
        db.event("development_review_call",json!({"session":"interrupted","head":review["head"],"tool":"record_finding","body":{"summary":"Late counterexample","severity":"blocking"},"receipt_id":"late"}),Some(&done),None)?;
        assert!(validate_snapshot(db,&done,review).is_err());
        Ok(())
    })?;
    assert_eq!(fs::read_to_string(rt.root.join("answer.txt"))?, "41\n");
    Ok(())
}

#[test]
fn unchanged_rejected_candidate_pauses_before_spending_another_session() -> Result<()> {
    let (_dir, rt, task) = fixture()?;
    rt.store.write(|db| {
        let inputs = review_inputs(db, &task)?;
        db.event(
            "review_rejected",
            json!({"review":{"inputs":inputs,"binding":binding(&task)?}}),
            Some(&task),
            None,
        )?;
        Ok(())
    })?;
    rt.process_task(&task)?;
    let paused = rt.store.get(&task.id)?;
    assert_eq!(
        paused.data["block"]["reason"], "review_coverage",
        "{}",
        paused.data
    );
    assert!(rt.store.task_events(&task, "pi_session", 1)?.is_empty());
    assert!(!review_matches(&paused, &rt.settings.policy));
    Ok(())
}

const SCOPED: &str =
    "1 independent review for the introduction. Require 5 independent reviews for the migration.";

#[test]
fn scoped_review_directions_require_six_independent_receipts() -> Result<()> {
    let (_dir, rt, task) = fixture_for(SCOPED)?;
    rt.process_task(&task)?;
    let done = rt.store.get(&task.id)?;
    assert_eq!(done.phase, "done", "{}", done.data);
    let review = &done.data["review"];
    let rows = review["directions"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0]["review_obligation"]["scope"], "introduction");
    for (n, row) in rows[1..].iter().enumerate() {
        assert_eq!(
            row["review_obligation"],
            json!({"scope":"migration","minimum":5,"ordinal":n+1})
        );
    }
    assert!(review_matches(&done, &rt.settings.policy));
    let mut wrong = review.clone();
    wrong["directions"][4]["review_obligation"] = rows[0]["review_obligation"].clone();
    wrong["review_digest"] = json!(seal(&wrong));
    assert!(!approved(&done, &wrong));
    Ok(())
}

#[test]
fn scoped_review_budget_does_not_waive_the_sixth_judgment() -> Result<()> {
    let (_dir, rt, task) = fixture_for(SCOPED)?;
    let path = rt.root.join(".loop.toml");
    fs::write(
        &path,
        format!(
            "{}\n[run]\ntask_session_limit=5\n",
            fs::read_to_string(&path)?
        ),
    )?;
    let rt = Runtime::for_test(&rt.root)?;
    assert_eq!(rt.settings.policy, task.data["policy"]);
    rt.process_task(&task)?;
    let stopped = rt.store.get(&task.id)?;
    assert!(!review_matches(&stopped, &rt.settings.policy));
    assert_eq!(
        stopped.data["block"]["reason"], "task_budget",
        "{}",
        stopped.data
    );
    assert_eq!(plan(&stopped, &[]).0, 6);
    assert_eq!(
        rt.store
            .task_events(&task, "development_review_direction", 10)?
            .len(),
        5
    );
    assert!(
        rt.store
            .task_events(&task, "candidate_approved", 1)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn scope_changes_require_an_operator_reply_for_the_exact_receipt_and_candidate() -> Result<()> {
    let (_dir, _rt, mut task) = fixture()?;
    let mut review = json!({"head":task.data["candidate"],"goals":[{"id":1,"text":"Support offline recovery"}],
        "acceptance":[{"id":1,"state":"tradeoff_pending","summary":"Require connectivity"}],
        "open_findings":[{"receipt_id":"recovery","head":task.data["candidate"],"body":{"goal_id":1,"state":"tradeoff_pending","summary":"Require connectivity"}},
        {"receipt_id":"unrelated","head":task.data["candidate"],"body":{"goal_id":1,"severity":"blocking","summary":"Order duplicated"}}]});
    let question = scope_question(&task, &review).unwrap();
    assert!(question.contains("Support offline recovery"));
    assert_eq!(coverage_rows(&review)[0]["status"], "tradeoff_pending");
    task.data["development_scope_requests"]["d1"] = scope_request(&review);
    for (id, choice) in [("d1", "A"), ("d1", "text"), ("other", "B")] {
        task.data["decisions"] = json!([{"id":id,"choice":choice,"revision":task.revision}]);
        assert_eq!(accepted_changes(&task), json!({}));
    }
    task.data["decisions"] =
        json!([{"id":"d1","choice":"B","revision":task.revision,"question":question}]);
    let granted = accepted_changes(&task);
    assert_eq!(granted["recovery"]["decision_id"], "d1");
    assert!(granted["unrelated"].is_null());
    review["dispositions"] = json!([{"receipt_id":"recovery","outcome":"accepted_change"}]);
    review["acceptance"][0]["state"] = json!("verified");
    review["accepted_changes"] = granted;
    assert_eq!(coverage_rows(&review)[0]["status"], "accepted_change");
    task.data["candidate"] = json!("other");
    assert_eq!(accepted_changes(&task), json!({}));
    Ok(())
}

#[test]
fn local_change_is_one_direction_and_cross_module_or_child_integration_is_not() -> Result<()> {
    let (_dir, _rt, mut task) = fixture()?;
    task.spec = json!({"objective":"Return 42"});
    assert_eq!(plan(&task, &["src/a.rs".into()]).0, 1);
    assert_eq!(
        plan(&task, &["src/a/mod.rs".into(), "src/b/mod.rs".into()]).0,
        3
    );
    task.data["children"] = json!(["a", "b"]);
    assert_eq!(plan(&task, &[]).0, 3);
    Ok(())
}
