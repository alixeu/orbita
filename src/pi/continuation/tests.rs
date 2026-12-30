use super::*;
use crate::{brainstorming::spec_from_text, store::TaskMode};

#[test]
fn compact_memory_keeps_latest_decisions_and_separates_evaluators() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let (mut task, run) = rt.store.write(|db| {
        let task = db.add_fixture(
            &spec_from_text("核对假设")?,
            Value::Null,
            TaskMode::Brainstorming,
        )?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let input = json!({"version":1,"base":"sha","role_id":"research_lead","spec":task.spec});
    let plan = Thread::open(&task, "brainstorm_overall", &input).unwrap();
    for (key, summary) in [(0, "纠正前"), (0, "更新后"), (0, "更新后"), (1, "备选")] {
        let call = json!({"name":"remember_decision","args":{"category":"decisions","key":key.to_string(),"summary":summary,"reason":"核".repeat(1200),"status":"limited"}});
        plan.record(&rt, &run, &input, "plan", &call.to_string())?;
    }
    let dialogue = |summary: &str| {
        json!({"version":1,"base":"sha","role_id":"research_lead",
        "action":"research_supervise","requester":"analyst-1","summary":summary})
    };
    rt.store.event(
        "research_dialogue",
        dialogue("复核后采用"),
        Some(&task),
        Some(&run),
    )?;
    let mut context = crate::patch(
        &input,
        json!({"role_id":"research_lead","untrusted_objections":["反证".repeat(crate::brainstorming::evidence::INLINE_BUDGET / 6)]}),
    );
    let synthesize = Thread::open(&task, "brainstorm_synthesize", &context).unwrap();
    assert_eq!(synthesize.id, plan.id);
    synthesize.restore(&rt, &mut context)?;
    assert_eq!(
        context["untrusted_adjudications"][0]["summary"],
        "复核后采用"
    );
    assert_eq!(context["memory_index"].as_array().unwrap().len(), 2);
    assert!(!context.to_string().contains("纠正前"));
    let pages = crate::brainstorming::evidence::prepare(&mut context, vec![]);
    assert!(pages.iter().any(|v| v["data"]["summary"] == "更新后"));
    assert_eq!(context["spec"], task.spec);
    assert_eq!(context["memory_index"][0][2], "limited");
    for change in [
        json!({"base":"new"}),
        json!({"base":null}),
        json!({"version":2}),
    ] {
        let mut other = crate::patch(&input, change);
        Thread::open(&task, "research_supervise", &other)
            .unwrap()
            .restore(&rt, &mut other)?;
        assert!(other.get("untrusted_memory").is_none());
    }
    assert!(Thread::open(&task, "brainstorm_verify", &input).is_none());
    assert!(Thread::open(&task, "research_analyze", &input).is_none());
    task.data["research_outline"] = json!({"scale":{"mode":"independent"}});
    assert!(Thread::open(&task, "research_supervise", &input).is_none());
    let mut isolated = crate::patch(&input, json!({"researcher":"analyst-1"}));
    Thread::open(&task, "research_supervise", &isolated)
        .unwrap()
        .restore(&rt, &mut isolated)?;
    assert!(isolated.get("untrusted_memory").is_none());

    let next = rt.store.write(|db| {
        db.abandon(&run)?;
        let next =
            db.apply_brainstorm_guidance(&db.get(&task.id)?, json!({"message":"重新核对"}), false)?;
        let run = db.start(&next)?;
        db.event(
            "research_dialogue",
            dialogue("更正"),
            Some(&next),
            Some(&run),
        )?;
        Ok(next)
    })?;
    assert_eq!(next.data["work_state"]["epoch"], 2);
    let mut fresh = input.clone();
    Thread::open(&next, "brainstorm_synthesize", &fresh)
        .unwrap()
        .restore(&rt, &mut fresh)?;
    assert!(fresh.get("untrusted_memory").is_none());
    assert_eq!(
        fresh["untrusted_adjudications"].as_array().unwrap().len(),
        1
    );
    assert_eq!(fresh["untrusted_adjudications"][0]["summary"], "更正");
    Ok(())
}

#[test]
fn development_memory_stays_with_the_worker_across_turns() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let (parent, run) = rt.store.write(|db| {
        let parent = db.add_description("Dev Memory Epic")?;
        let run = db.start(&parent)?;
        Ok((parent, run))
    })?;
    let input = json!({"base":"sha0"});
    let plan = Thread::open(&parent, "plan", &input).unwrap();
    let call = json!({"name":"remember_decision","args":{
        "category":"decisions","key":"storage_format","summary":"使用 WAL 事务写投影表",
        "reason":"崩溃恢复零丢失","status":"adopted"
    }});
    plan.record(&rt, &run, &input, "planner", &call.to_string())?;

    rt.store.event(
        "work_memory",
        json!({"logical_thread":"dev_lead","version":parent.revision,"base":"sha0",
            "category":"decisions","key":"storage_format","summary":"private"}),
        Some(&parent),
        Some(&run),
    )?;
    let mut context = json!({"base":"sha1"});
    Thread::open(&parent, "implement", &context)
        .unwrap()
        .restore(&rt, &mut context)?;
    assert_eq!(
        context["untrusted_memory"][0]["summary"],
        call["args"]["summary"]
    );
    for phase in ["review", "pr_review"] {
        assert!(Thread::open(&parent, phase, &input).is_none());
    }

    let child = rt.store.write(|db| {
        let split = db.split_task(
            &parent,
            &[crate::settings::spec_from_text("Build the projection")?],
            json!({"base":"sha0","policy":"p1","plan":"Build"}),
            json!({}),
            &run,
        )?;
        db.get(split.data["children"][0].as_str().unwrap())
    })?;
    let error = plan
        .record(&rt, &run, &input, "planner", &call.to_string())
        .unwrap_err();
    assert!(error.is::<crate::store::StaleTask>());
    assert!(child.data.get("context_mode").is_none());
    assert!(child.data.get("preceding_deliveries").is_none());
    let mut context = input.clone();
    Thread::open(&child, "plan", &context)
        .unwrap()
        .restore(&rt, &mut context)?;
    assert!(context.get("untrusted_memory").is_none());
    assert!(context.get("memory_index").is_none());
    Ok(())
}
