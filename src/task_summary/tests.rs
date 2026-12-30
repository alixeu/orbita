use super::*;
use crate::{Runtime, now};

#[test]
fn frozen_names_follow_actual_assignments_without_changing_addresses() -> Result<()> {
    use crate::interaction::{Address, Node};
    use crate::orchestration::{
        dag,
        model::{NodePolicy, WorkState},
    };
    let snapshot = crate::workflow::config::load_text(
        std::path::Path::new("custom.json"),
        &json!({"name":"勘误\n核对","entry":"owner","roles":{
            "owner":{"name":"主编","prompt":"private-instructions","hooks":{"after_agent":[{"handler":"agent:proof"}]}},
            "proof":{"name":"校对","prompt":"private-review"},
            "facts":{"name":"查证 token=hidden-value","prompt":"private-check","description":"private-about"},
            "source":{"prompt":"private-search"}
        }}).to_string(),
    )?;
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let initial = db.add_fixture(&crate::brainstorming::spec_from_text("核对数字")?,
            json!({"agent_workflow":snapshot}), TaskMode::Brainstorming)?;
        let jobs = vec![
            json!({"title":"年度数据","workflow_role":"facts","role":"facts","assignment_generation":0}),
            json!({"title":"单位","workflow_role":null,"role":"facts","assignment_generation":0}),
        ];
        let task = db.test_transition(&initial,"brainstorm_plan","framed",crate::patch(&initial.data,json!({
            "research_base":"base","research_frame":{"analysts":jobs},"work_state":{"step":"analyze","epoch":1,"stalled":0},
            "research_outline":{"summary":"分项核对"}})),json!({}))?;
        let flat = brainstorming_roles(&task.data);
        assert_eq!(flat[0]["role"], "勘误 核对 · 主编 · 规划");
        assert_eq!(flat[1]["role"], "查证 token=[redacted] · 年度数据");
        assert_eq!(flat[2]["role"], "会话 · 单位");
        let run = db.start(&task)?;
        dag::sync_research_plan(db,&task,Some(&run),&jobs,&[],false)?;
        let parent = dag::find_research_node(db,&task,"analyst-0")?.unwrap();
        let child = dag::upsert_research_node(db,&task,Some(&run),&parent,"analyst-0.0","年鉴","公开报告",
            WorkState::Working,0,&NodePolicy::default(),None)?;
        db.execute("UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",
            rusqlite::params![child.node_id,json!({"assignment":{"workflow_role":"source"}})])?;
        let display = db.brainstorm_display(&task)?;
        let rows = brainstorming_roles(&display.data);
        assert_eq!(rows.len(),4);
        assert_eq!(rows[0]["role"], "勘误 核对 · 主编");
        assert_eq!(rows[1]["role"], "D1 · 查证 token=[redacted] · 年度数据");
        assert_eq!(rows[2]["role"], "D2 · source · 年鉴");
        assert_eq!(rows[2]["parent"], "researcher-0");
        assert_eq!(rows[3]["role"], "D1 · 会话 · 单位");
        for (key,name) in [("", "勘误 核对 · 主编"),("analyst-0", "查证 token=[redacted] · 年度数据"),
            (child.node_id.as_str(), "source · 年鉴"),("analyst-1", "会话 · 单位")] {
            let address = Address::new(&task,key.into());
            let target = db.telegram_target(&address)?;
            assert_eq!(target.address(),address);
            assert_eq!(target.name(),name);
        }
        for value in [flat,rows] {
            let text = serde_json::to_string(&value)?;
            for private in ["private-","hidden-value","校对"] {
                assert!(!text.contains(private),"{text}");
            }
        }
        assert_eq!(db.get(&task.id)?.data, task.data);
        let mut damaged = task;
        damaged.data["agent_workflow"]["definition"]["name"] = json!("伪造名称");
        assert_eq!(Node::Task.name(&damaged),"任务");
        assert_eq!(Node::Analyst(0).name(&damaged),"会话 · 年度数据");
        Ok(())
    })
}

#[test]
fn queue_shows_live_delegation_and_completed_work() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task,run)=store.write(|db|{
        let task=db.add_topic("实时议题")?;
        let run=db.start(&task)?;
        for data in [json!({"version":1,"role_id":"research_lead","phase":"brainstorm_overall","session_id":"root"}),
            json!({"version":1,"role_id":"research_lead","phase":"web_research","role":"web_researcher","session_id":"worker","parent_session":"root","request_id":"w"})]{
            db.event("pi_session",data,Some(&task),Some(&run))?;
        }
        Ok((task,run))
    })?;
    let rows = || store.read(Runtime::queue_rows);
    let initial = rows()?;
    let tree = Tree::expanded(&initial, TaskMode::Brainstorming);
    assert_eq!(
        tree.rows.iter().map(|r| r.depth).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert_eq!(
        tree.rows[1].title(),
        "brainstorming · 头脑风暴主持人 · 规划"
    );
    assert!(tree.rows[2].title().starts_with("联网会话 #"));
    assert_eq!(tree.rows[0].title(), "实时议题");
    assert_eq!(initial[0]["research_run"]["status"], "running");
    let roles = &initial[0]["brainstorm_roles"];
    assert_eq!(roles[0]["state"], "等联网回报");
    assert!(
        roles[0]["wait"]
            .as_str()
            .unwrap()
            .contains("等回报 · 联网会话 #")
    );
    assert_eq!(roles[1]["state"], "运行中...");
    store.write(|db| {
        db.event(
            "web_research_result",
            json!({"version":1,"request_id":"w","report":{"status":"researched"}}),
            Some(&task),
            Some(&run),
        )
    })?;
    let returned = rows()?;
    let roles = &returned[0]["brainstorm_roles"];
    assert_eq!(roles[0]["state"], "运行中...");
    assert_eq!(roles[1]["state"], "已回报");
    assert_eq!(initial[0]["progress"]["percent"], 0);
    assert_eq!(initial[0]["usage"]["total"], 0);
    assert_eq!(returned[0]["title"], "实时议题");
    Ok(())
}

#[test]
fn interrupted_research_does_not_look_running() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db|{
        let task=db.add_topic("中断")?;
        let run=db.start(&task)?;
        db.event("pi_session",json!({"version":1,"role_id":"research_lead","phase":"brainstorm_overall","session_id":"test"}),Some(&task),Some(&run))?;
        db.abandon(&run)?;
        Ok(())
    })?;
    let rows = store.read(Runtime::queue_rows)?;
    assert_eq!(rows[0]["research_run"]["status"], "superseded");
    assert!(rows[0]["research_run"]["last_activity_at"].is_i64());
    assert_eq!(rows[0]["awaiting_resume"], true);
    assert_ne!(rows[0]["brainstorm_roles"][0]["state"], "运行中...");
    Ok(())
}

#[test]
fn retry_shows_failure_and_keeps_only_reports_for_the_same_assignment() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db|{
        let task=db.add_topic("重试")?;
        let mut data=crate::patch(&task.data,json!({"research_base":"base","work_state":{"step":"analyze","epoch":1,"stalled":0},
            "research_outline":{"summary":"计划"},
            "research_frame":{"analysts":[{"title":"产品"},{"title":"投资"},{"title":"验证"}]}}));
        let task=db.test_transition(&task,"brainstorm_plan","work_step",data.clone(),json!({}))?;
        let run=db.start(&task)?;
        let session=json!({"version":1,"role_id":"research_lead","session_id":"chair","phase":"brainstorm_overall"});
        db.event("brainstorm_dispatch",crate::patch(&session,json!({"targets":[{"recipient":"analyst-0","title":"产品"},{"recipient":"analyst-1","title":"投资"},{"recipient":"analyst-2","title":"验证"}]})),Some(&task),Some(&run))?;
        for (index,base) in [(0,"base"),(2,"wrong")] {
            db.event("research_contribution",json!({"action":"research_analyze","base":base,"version":1,
                "role_id":format!("analyst-{index}"),"recipient":"research_lead","contribution":{"result":{"summary":"完成"}}}),Some(&task),Some(&run))?;
        }
        data["action_error"]=json!({"count":3,"message":"Research session failed (analyst-1): A research plan needs at least one assignment."});
        let task=db.transition(&task,"brainstorm_plan","action_failed",data,json!({}),Some(&run),now()+60)?;
        let display=db.brainstorm_display(&task)?;
        let rows=brainstorming_roles(&display.data);
        assert!(rows[0]["progress"].is_null());
        let feedback=super::dispatch_feedback(&display,&session).unwrap();
        assert!(feedback.contains("已回报 1/3") && feedback.contains("会话 · 产品 → brainstorming · 头脑风暴主持人：已回报 #"),"{feedback}");
        assert!(feedback.contains("会话 · 投资 → brainstorming · 头脑风暴主持人：尚未回报"));
        assert!(feedback.contains("会话 · 验证 → brainstorming · 头脑风暴主持人：尚未回报"));
        assert!(super::dispatch_feedback(&display,&json!({"role_id":"research_lead","session_id":"other"})).is_none());
        let retry=display.data["research_run"]["retry"].as_str().unwrap();
        assert!(retry.contains("后重试") && retry.contains("已失败 3 次 · 会话 · 投资"),"{retry}");
        assert!(task.data["research_ideas"].is_null());
        Ok(())
    })
}

#[test]
fn a_plan_alone_does_not_make_a_group_active() {
    let data = json!({"work_state":{"step":"analyze","epoch":1,"stalled":0},"research_run":{"status":"superseded"},
        "research_outline":{"summary":"总体规划"},
        "research_frame":{"analysts":[{"title":"A","detail":"查证"}]},
        "display_events":[
        {"kind":"pi_session","id":1,"role":"analyst-0","phase":"research_analyze","session":"a","running":0},
        {"kind":"agent_reply","id":2,"session":"a"},
        {"kind":"pi_session","id":3,"role":"analyst-0","phase":"research_analyze","session":"a","running":0}]});
    let rows = brainstorming_roles(&data);
    assert!(
        rows.iter()
            .any(|row| row["id"] == "research_lead" && row["state"] == "")
    );
    assert!(rows.iter().any(|row| {
        row["id"] == "researcher-0"
            && row["state"] == "会话已结束"
            && row["summary"] == "会话已结束"
    }));
}

#[test]
fn queue_distinguishes_pending_work_from_waiting_managers() {
    let data = json!({"work_state":{"step":"analyze","epoch":1,"stalled":0},"research_run":{"status":"running"},
    "research_outline":{"summary":"总体规划"},
    "research_frame":{"analysts":[
        {"title":"执行","detail":"查证"},{"title":"排队","detail":"复查"}]},
    "display_events":[
        {"kind":"pi_session","id":1,"role":"analyst-0","phase":"research_analyze","session":"a","running":1}
    ]});
    let rows = brainstorming_roles(&data);
    assert_eq!(rows[0]["summary"], "总体规划");
    assert_eq!(rows[0]["state"], "等委派回报");
    assert!(rows[0]["progress"].is_null());
    assert_eq!(rows[1]["state"], "运行中...");
    assert_eq!(rows[2]["state"], "待启动");
    assert!(rows[0]["wait"].as_str().unwrap().contains("执行"));
    assert!(rows[0]["wait"].as_str().unwrap().contains("排队"));
    assert_eq!(rows[2]["wait"], "");
}

#[test]
fn task_tree_keeps_plan_groups_and_execution_order() {
    let rows = [
        json!({"id":"parent","mode":"development"}),
        json!({"id":"first","parent_id":"parent","position":1,"plan_group":"导入逻辑"}),
        json!({"id":"nested","parent_id":"first","position":1}),
        json!({"id":"second","parent_id":"parent","position":2,"plan_group":"导入逻辑"}),
        json!({"id":"third","parent_id":"parent","position":3}),
        json!({"id":"fourth","parent_id":"parent","position":4,"plan_group":"导入逻辑"}),
        json!({"id":"fifth","parent_id":"parent","position":5,"plan_group":"导入逻辑","previous_plan":true}),
        json!({"id":"sixth","parent_id":"parent","position":6,"plan_group":"导入逻辑","previous_plan":true,"parent_revision":1}),
        json!({"id":"topic","mode":"brainstorming"}),
    ];
    let task = |id: &str| RowId::Task(id.into());
    let group = |id: &str| RowId::Group(id.into());
    let tree = Tree::expanded(&rows, TaskMode::Development);
    assert_eq!(tree.rows[1].title(), "导入逻辑");
    assert_eq!(
        tree.rows
            .into_iter()
            .map(|r| (r.id, r.depth))
            .collect::<Vec<_>>(),
        [
            (task("parent"), 0),
            (group("first"), 1),
            (task("first"), 2),
            (task("nested"), 3),
            (task("second"), 2),
            (task("third"), 1),
            (group("fourth"), 1),
            (task("fourth"), 2),
            (group("fifth"), 1),
            (task("fifth"), 2),
            (group("sixth"), 1),
            (task("sixth"), 2),
        ]
    );
}

#[test]
fn queue_attributes_cache_and_model_to_each_start() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let rows = store.write(|db| {
        let task = db.add_topic("缓存测试")?;
        let run = db.start(&task)?;
        for (id,model,level) in [("lead","a/b/main","high"),("one","p/web-a","low"),("two","p/web-b","medium")] {
            let web = id != "lead";
            db.event("pi_session",json!({
                "version":1, "role_id":"research_lead", "session_id":id,
                "phase": if web {"web_research"} else {"brainstorm_overall"},
                "role": if web {"web_researcher"} else {"research_lead"},
                "parent_session":if web {Some("lead")} else {None}, "request_id":id,
                "model":model, "thinking":level
            }),Some(&task),Some(&run))?;
        }
        for (id,input,read,write) in [("two",1000,0,0),("one",0,750,250),("lead",1000,0,0),("lead",0,3000,0)] {
            db.event("pi_trace",json!({
                "type":"message_end", "loop_session_id":id,
                "loop_role":if id=="lead" {"research_lead"} else {"web_researcher"},
                "message":{"role":"assistant","usage":{"input":input,"cacheRead":read,"cacheWrite":write,"output":500}}
            }),Some(&task),Some(&run))?;
        }
        Runtime::queue_rows(db)
    })?;
    let roles = rows[0]["brainstorm_roles"].as_array().unwrap();
    assert_eq!(roles.len(), 3);
    for (row, (amount, rate, model, thinking)) in std::iter::once(&rows[0]).chain(roles).zip([
        (8000, 0.625, "a/b/main", "high"),
        (5000, 0.75, "a/b/main", "high"),
        (1500, 0.75, "p/web-a", "low"),
        (1500, 0.0, "p/web-b", "medium"),
    ]) {
        assert_eq!(row["usage"]["total"], amount);
        assert_eq!(row["cache_hit_rate"], rate);
        assert_eq!(row["model"], model);
        assert_eq!(row["thinking"], thinking);
    }
    Ok(())
}
