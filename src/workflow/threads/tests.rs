use super::*;
use crate::{
    store::TaskMode,
    workflow::{builtin, tools},
};
use rusqlite::params;

mod implementation;
mod operator_followup;

struct Case {
    _dir: tempfile::TempDir,
    rt: Runtime,
    task: Task,
    run: String,
    product: WorkNode,
    tech: WorkNode,
    child: WorkNode,
}

fn context(node: &WorkNode) -> Value {
    json!({"orch_node_id":node.node_id,"assignment":{"assignment_generation":node.generation}})
}

impl Case {
    fn new() -> Result<Self> {
        Self::with_snapshot(builtin(TaskMode::Brainstorming)?)
    }

    fn with_snapshot(snapshot: Value) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
        )?;
        let (task,run,product,tech,child) = rt.store.write(|db| {
            let initial = db.add_local_mode(&crate::brainstorming::spec_from_text("验收协作工具")?,json!({"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]}),TaskMode::Brainstorming)?;
            let frame = json!({"analysts":[{"title":"产品","workflow_role":"product","assignment_generation":0},{"title":"技术","workflow_role":"tech","assignment_generation":0}]});
            let task = db.test_transition(&initial,"brainstorm_plan","framed",crate::patch(&initial.data,json!({
                "research_base":"base","work_state":{"step":"analyze","epoch":1,"stalled":0},"research_outline":{"scale":{"mode":"standard"}},"research_frame":frame})),json!({}))?;
            let run = db.start(&task)?;
            dag::sync_research_plan(db,&task,Some(&run),frame["analysts"].as_array().unwrap(),&[],false)?;
            let product = dag::find_research_node(db,&task,"analyst-0")?.unwrap();
            let tech = dag::find_research_node(db,&task,"analyst-1")?.unwrap();
            let child = dag::upsert_research_node(db,&task,Some(&run),&tech,"analyst-1.0","技术验证","检查游客数据",WorkState::Working,0,&NodePolicy::default(),None)?;
            db.execute("UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",params![child.node_id,json!({"assignment":{"workflow_role":null,"role":"tech"}})])?;
            Ok((task,run,product,tech,child))
        })?;
        Ok(Self {
            _dir: dir,
            rt,
            task,
            run,
            product,
            tech,
            child,
        })
    }

    fn call(&self, node: Option<&WorkNode>, id: &str, name: &str, args: Value) -> Result<Value> {
        let input = node.map(context).unwrap_or_else(|| json!({}));
        tools::call(
            &self.rt,
            &self.task,
            &self.run,
            "brainstorm_overall",
            &input,
            &json!({"name":name,"args":args,"call_id":id,"session_id":"s"}),
        )
    }

    fn messages(&self) -> Result<Vec<crate::orchestration::model::WorkMessage>> {
        self.rt.store.read(|db| {
            mailbox::list_messages(
                db,
                &self.task.id,
                self.task.revision,
                self.tech.plan_version,
            )
        })
    }
}

#[test]
fn capabilities_rank_only_the_bound_callers_preferences() -> Result<()> {
    let snapshot = crate::workflow::config::inline(std::path::Path::new("roles.json"), &json!({
        "name":"Routing", "entry":"lead", "roles":{
            "lead":{"prompt":"Plan", "hooks":{"after_agent":[{"handler":"agent:product"}]}},
            "tech":{"prompt":"Analyze", "delegates":["web","lead"], "wait_for":["product","lead"]},
            "product":{"prompt":"Review"},
            "web":{"prompt":"Private instructions", "name":"Researcher", "description":"Find public sources", "web_search":true}
        }
    }).to_string())?;
    let c = Case::with_snapshot(snapshot)?;
    let query = |binding: Value| {
        tools::call_with_tools(
            &c.rt,
            &c.task,
            &c.run,
            "research_analyze",
            &json!({"assignment":{"workflow_role":binding,"role":"tech"}}),
            &json!({"name":"orchestrator_capabilities","args":{}}),
            &["orchestrator_capabilities", "delegate_task"],
        )
    };
    let caps = query(json!("tech"))?;
    assert_eq!(caps["role"], "tech");
    let routes = crate::array_items(&caps["roles"])
        .map(|r| json!([r["id"], r["preferred"], r["wait_required"]]))
        .collect::<Vec<_>>();
    assert_eq!(
        json!(routes),
        json!([
            ["web", true, false],
            ["lead", true, true],
            ["product", false, true],
            ["tech", false, false]
        ])
    );
    let web = &caps["roles"][0];
    assert_eq!(web["name"], "Researcher");
    assert_eq!(web["description"], "Find public sources");
    assert_eq!(web["web_search"], true);
    assert_eq!(web["public_question_only"], true);
    assert_eq!(web["references"], false);
    assert!(!caps.to_string().contains("Private instructions"));
    let general = query(Value::Null)?;
    assert_eq!(general["role"], Value::Null);
    assert!(
        crate::array_items(&general["roles"])
            .all(|r| r["preferred"] == false && r["wait_required"] == false)
    );
    Ok(())
}

#[test]
fn capabilities_keep_prompts_private_and_expose_registered_operations() -> Result<()> {
    let c = Case::new()?;
    let capability = tools::call(
        &c.rt,
        &c.task,
        &c.run,
        "hook_agent",
        &json!({"workflow_role":"critic"}),
        &json!({"name":"orchestrator_capabilities","args":{}}),
    )?;
    assert!(crate::array_items(&capability["roles"]).any(|role| role["id"] == "critic"));
    let registered: Vec<_> = tools::schemas(&c.task)
        .into_iter()
        .map(|schema| schema["name"].clone())
        .collect();
    let mut active = registered.clone();
    active.extend(crate::pi::NATIVE_TOOLS.map(Value::from));
    assert_eq!(capability["tools"], json!(active));
    assert_eq!(capability["delegation"], Value::Null);
    assert!(
        crate::array_items(&capability["roles"])
            .all(|r| r.get("prompt").is_none() && r["description"].is_string())
    );
    let chat = tools::chat_schemas();
    let read_ids = |schemas: &[Value]| {
        schemas.iter().find(|t|t["name"]=="thread_read").unwrap()["parameters"]["properties"]["message_id"]["type"].clone()
    };
    assert_eq!(read_ids(&chat), "string");
    assert_eq!(
        read_ids(&tools::schemas(&c.task)),
        json!(["integer", "string"])
    );
    let delegate = chat.iter().find(|t| t["name"] == "delegate_task").unwrap();
    let fields = &delegate["parameters"]["properties"];
    assert!(fields.get("role").is_none());
    assert_eq!(
        fields["references"]["items"]["properties"]["message_id"]["type"],
        "string"
    );
    for name in &registered {
        assert!(chat.iter().any(|tool| tool["name"] == *name));
    }
    let mut damaged = c.task.clone();
    damaged.data["agent_workflow_digest"] = json!("unverified");
    assert!(tools::schemas(&damaged).is_empty());
    let mut legacy = c.task.clone();
    legacy.data = json!({});
    assert!(tools::schemas(&legacy).is_empty());
    assert!(
        tools::call(
            &c.rt,
            &legacy,
            &c.run,
            "plan",
            &json!({}),
            &json!({"name":"thread_list","args":{}})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn development_grandchild_reads_only_the_live_plan_and_sends_to_parent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let snapshot = builtin(TaskMode::Development)?;
    let (root,parent,peer,grandchild,run,other)=rt.store.write(|db| {
        let spec=crate::settings::spec_from_text;
        let other=db.add_local(&spec("Another workflow")?,json!({"agent_workflow":snapshot}))?;
        let root=db.add_local(&spec("Implement handling")?,json!({"agent_workflow":snapshot}))?;
        let fields=json!({"base":"input","policy":"p","plan":"Integrate"});
        let child=crate::patch(&spec("Build adapter")?,json!({"role":"implementer","delegation_risk":"cross_domain","delegation_reason":"Verify protocol","paths":["src/adapter.rs"]}));
        let root=db.split_task(&root,&[child,spec("Write docs")?],fields.clone(),json!({}),&db.start(&root)?)?;
        let child=db.get(string(&root.data,"active_child")?)?;
        let child=db.split_task(&child,&[spec("Check protocol")?,spec("Prepare report")?],fields,json!({}),&db.start(&child)?)?;
        let peer=db.get(child.data["children"][1].as_str().unwrap())?;
        db.event("todo_list_updated",json!({"role":peer.id,"todos":[{"text":"核对","status":"pending"}]}),Some(&peer),None)?;
        let active=db.get(string(&child.data,"active_child")?)?;
        let run=db.start(&active)?;
        Ok((root,child,peer,active,run,other))
    })?;
    let call = |name, args| {
        tools::call(
            &rt,
            &grandchild,
            &run,
            "plan",
            &json!({}),
            &json!({"name":name,"args":args,"call_id":"tool","session_id":"grandchild"}),
        )
    };
    let (parent_node, peer_node, other_node) = rt.store.write(|db| {
        let make_node = |task: &Task| {
            dag::ensure_root_node(
                db,
                task,
                dag::plan_version(task),
                Domain::Research,
                string(&task.spec, "title")?,
                string(&task.spec, "objective")?,
                NodePolicy::default(),
                None,
            )
        };
        for (member, text) in [
            (&parent, "父级原文"),
            (&peer, "同伴原文"),
            (&other, "其他项目"),
        ] {
            db.event(
                "agent_reply",
                json!({"phase":"implement","text":text}),
                Some(member),
                None,
            )?;
        }
        Ok((make_node(&parent)?, make_node(&peer)?, make_node(&other)?))
    })?;
    rt.store.write(|db| {
        let private=dag::upsert_research_node(db,&peer,None,&peer_node,"analyst-0","Private","Do not share",WorkState::Working,0,&NodePolicy::default(),None)?;
        db.event("pi_session",json!({"session_id":"peer-private","orch_node_id":private.node_id,"assignment_generation":private.generation}),Some(&peer),None)?;
        for (member, id) in [(&parent, "parent-pi"), (&other, "foreign-pi")] {
            let data = json!({"session_id":id,"phase":"implement","text":id});
            for kind in ["pi_session", "agent_reply"] {
                db.event(kind, data.clone(), Some(member), None)?;
            }
        }
        Ok(())
    })?;
    assert_eq!(
        call(
            "thread_read",
            json!({"thread_id":"parent-pi","view":"messages"})
        )?["messages"][2]["text"],
        "parent-pi"
    );
    assert!(
        call(
            "thread_read",
            json!({"thread_id":"foreign-pi","view":"messages"})
        )
        .is_err()
    );
    // A verified peer root does not grant access to its private assignments.
    for (name, args) in [
        (
            "thread_read",
            json!({"thread_id":"peer-private","view":"messages"}),
        ),
        ("thread_list", json!({"task_id":"peer-private"})),
        (
            "thread_send",
            json!({"to":"peer-private","message":"unauthorized"}),
        ),
        ("task_status", json!({"task_id":"peer-private"})),
    ] {
        assert!(call(name, args).is_err(), "{name}");
    }
    assert_eq!(
        call("task_status", json!({"task_id":"parent-pi"}))?["task_id"],
        parent.id
    );
    let list = call("thread_list", json!({}))?;
    assert_eq!(list["total"], 5);
    for (id, text) in [
        ("parent", "父级原文"),
        (parent.id.as_str(), "父级原文"),
        (parent_node.node_id.as_str(), "父级原文"),
        (peer.id.as_str(), "同伴原文"),
        (peer_node.node_id.as_str(), "同伴原文"),
    ] {
        let response = call("thread_read", json!({"thread_id":id,"view":"messages"}))?;
        assert_eq!(response["messages"][1]["text"], text, "thread {id}");
    }
    for (member, node) in [(&parent, &parent_node), (&peer, &peer_node)] {
        let filtered = call("thread_list", json!({"task_id":node.node_id}))?;
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["threads"][0]["task_id"], member.id);
        assert_eq!(filtered["threads"][0]["node_id"], node.node_id);
    }
    assert_eq!(
        call("thread_read", json!({"thread_id":"root","view":"messages"}))?["source"]["task_id"],
        root.id
    );
    assert!(
        call(
            "thread_read",
            json!({"thread_id":other_node.node_id,"view":"messages"})
        )
        .is_err()
    );
    assert!(call("thread_list", json!({"task_id":other_node.node_id})).is_err());
    rt.store.read(|db| {
        let current = dag::find_root_node(
            db,
            &grandchild.id,
            grandchild.revision,
            dag::plan_version(&grandchild),
        )?
        .unwrap();
        let args = json!({"thread_id":"parent","view":"messages"});
        assert_eq!(
            history::read(db, &grandchild, &current, &args)?["messages"][1]["text"],
            "父级原文"
        );
        assert!(history::read(db, &grandchild, &other_node, &args).is_err());
        assert!(history::list(db, &grandchild, &other_node, &json!({})).is_err());
        Ok(())
    })?;
    assert_eq!(
        call("task_status", json!({"task_id":"root"}))?["task_id"],
        root.id
    );
    assert_eq!(
        call("task_status", json!({"task_id":"parent"}))?["task_id"],
        parent.id
    );
    assert_eq!(
        call("thread_read", json!({"thread_id":peer.id,"view":"todos"}))?["todos"][0]["step"],
        "核对"
    );
    assert!(
        call(
            "thread_read",
            json!({"thread_id":other.id,"view":"messages"})
        )
        .is_err()
    );
    let sent = call("thread_send", json!({"to":"parent","message":"子任务进展"}))?;
    assert_eq!(sent["to"], "parent-pi");
    assert_eq!(sent["delivery"], "queued");
    assert_eq!(
        call("thread_send", json!({"to":"parent","message":"子任务进展"}))?,
        sent
    );
    let read = call(
        "thread_read",
        json!({"thread_id":parent.id,"view":"messages","message_id":sent["message_id"]}),
    )?;
    assert_eq!(read["messages"][0]["text"], "子任务进展");
    assert_eq!(read["messages"][0]["delivery_state"], "queued");
    // An independent review is not a receipt for the planner. Only its own
    // next authoring prompt can consume this pending message.
    rt.store.write(|db| {
        assert!(development_inbox(db, &parent)?.is_empty());
        db.event(
            "dev_finding",
            json!({"recipient":parent.id,"recipient_revision":parent.revision,
            "message":"unrelated tree","request_id":"workflow:unauthorized"}),
            Some(&other),
            None,
        )?;
        assert_eq!(history::findings(db, &parent, i64::MAX)?.len(), 1);
        let review =
            db.test_transition(&parent, "review", "testing", parent.data.clone(), json!({}))?;
        assert!(development_inbox(db, &review)?.is_empty());
        let resumed = db.test_transition(
            &review,
            "implement",
            "testing",
            review.data.clone(),
            json!({}),
        )?;
        let items = development_inbox(db, &resumed)?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["message_id"], sent["message_id"]);
        let run = db.start(&resumed)?;
        let prompt = json!({"untrusted_development_messages":items});
        assert!(observe_development(db, &resumed, "stale", "caller", &prompt).is_err());
        observe_development(db, &resumed, &run, "caller", &json!({}))?;
        assert_eq!(development_inbox(db, &resumed)?, items);
        for _ in 0..2 {
            observe_development(db, &resumed, &run, "caller", &prompt)?;
        }
        assert!(development_inbox(db, &resumed)?.is_empty());
        assert_eq!(
            db.task_events(&resumed, "workflow_development_observed", 10)?
                .len(),
            1
        );
        let delivered = history::findings(db, &resumed, i64::MAX)?;
        assert_eq!(delivered[0].1["observed_session_id"], "caller");
        db.abandon(&run)?;
        db.test_transition(
            &resumed,
            "children",
            "testing",
            resumed.data.clone(),
            json!({}),
        )?;
        Ok(())
    })?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.parent_revision',0) WHERE id=?1",
            [&peer.id],
        )?;
        Ok(())
    })?;
    assert!(call("thread_read", json!({"thread_id":peer.id,"view":"todos"})).is_err());
    Ok(())
}

#[test]
fn bound_chat_views_pin_pages_without_exposing_other_tasks() -> Result<()> {
    let history = json!({"thread_id":"chat","messages":[{"message_id":"a","text":"one"},{"message_id":"b","text":"two"}],"tasks":["unrelated"],"plan":[{"step":"check"}],"version":2});
    let read = |args| history::source_view(&history, &args);
    let page = read(json!({"thread_id":"chat","view":"messages","limit":1}))?;
    assert_eq!(page["next_offset"], 1);
    assert!(page.get("tasks").is_none());
    assert_eq!(
        read(
            json!({"thread_id":"chat","view":"messages","message_id":"b","version":page["version"]})
        )?["messages"][0]["text"],
        "two"
    );
    assert_eq!(
        read(json!({"thread_id":"chat","view":"todos","version":2}))?["todos"][0]["step"],
        "check"
    );
    assert!(read(json!({"thread_id":"other","view":"messages"})).is_err());
    Ok(())
}

#[test]
fn thread_list_only_decodes_context_for_nested_assignments() -> Result<()> {
    let c = Case::new()?;
    let damage = |id: &str| {
        c.rt.store.write(|db| {
            db.execute(
                "UPDATE work_nodes SET context_spec_json='{' WHERE parent_id IS NULL OR node_id=?1",
                [id],
            )?;
            Ok(())
        })
    };
    damage(&c.tech.node_id)?;
    let list = c.call(None, "first", "thread_list", json!({"role":"tech"}))?;
    assert_eq!(list["threads"][0]["thread_id"], c.tech.node_id);
    damage(&c.child.node_id)?;
    assert!(c.call(None, "second", "thread_list", json!({})).is_err());
    Ok(())
}

#[test]
fn cross_branch_session_messages_todos_and_results_are_versioned() -> Result<()> {
    let c = Case::new()?;
    let read = |args| c.call(Some(&c.child), "read", "thread_read", args);
    let list = c.call(
        Some(&c.child),
        "list",
        "thread_list",
        json!({"role":"tech"}),
    )?;
    assert_eq!(list["total"], 1);
    assert_eq!(list["threads"][0]["thread_id"], c.tech.node_id);
    let p = &c.product.node_id;
    let event = json!({"session_id":"pi-product","phase":"research_analyze","version":c.product.plan_version,"orch_node_id":p,"assignment_generation":0,"text":"产品组原文"});
    c.rt.store.write(|db| {
        for kind in ["pi_session", "agent_reply"] {
            db.event(kind, event.clone(), Some(&c.task), Some(&c.run))?;
        }
        Ok(())
    })?;
    let listed = c.call(Some(&c.child), "list", "thread_list", json!({"task_id":p}))?;
    assert_eq!(listed["threads"][0]["thread_id"], "pi-product");
    assert_eq!(listed["threads"][0]["task_id"], *p);
    assert_eq!(
        c.call(
            Some(&c.child),
            "list",
            "thread_list",
            json!({"task_id":"pi-product"})
        )?,
        listed
    );
    let original = read(json!({"thread_id":"pi-product","view":"messages"}))?;
    assert_eq!(original["source"]["thread_id"], "pi-product");
    assert_eq!(original["source"]["node_id"], *p);
    assert_eq!(original["messages"][1]["text"], "产品组原文");
    assert_eq!(original, read(json!({"thread_id":p,"view":"messages"}))?);
    let first = read(json!({"thread_id":p,"view":"messages","limit":1}))?;
    assert_eq!(first["next_offset"], 1);
    let sent = c.call(
        Some(&c.child),
        "msg",
        "thread_send",
        json!({"to":"pi-product","message":"New message"}),
    )?;
    assert_eq!(sent["to"], "pi-product");
    assert_eq!(c.messages()?[0].recipient_id, *p);
    let second =
        read(json!({"thread_id":p,"view":"messages","offset":1,"version":first["version"]}))?;
    assert_eq!(second["messages"], json!([original["messages"][1]]));
    assert!(second["next_offset"].is_null());
    for item in ["确认", "修订"] {
        c.rt.store.record_todo_list(
            &c.task,
            &c.run,
            "research_analyze",
            p,
            Some(c.product.plan_version),
            &json!([{"text":item,"status":"pending"}]),
        )?;
    }
    let latest = read(json!({"thread_id":p,"view":"todos"}))?;
    assert_eq!(latest["todos"][0]["step"], "修订");
    let older = c.rt.store.task_events(&c.task, "todo_list_updated", 2)?[1]["id"].clone();
    assert_eq!(
        read(json!({"thread_id":p,"view":"todos","version":older}))?["todos"][0]["step"],
        "确认"
    );
    assert!(read(json!({"thread_id":"parent","view":"todos","version":older})).is_err());
    notify_fixture(
        &c.rt,
        &c.task,
        &c.run,
        &context(&c.product),
        "pi-product",
        "甲乙丙丁",
    )?;
    let result = read(json!({"thread_id":p,"view":"result","limit":2}))?;
    assert_eq!(result["result"]["summary"], "甲乙");
    for id in [p.as_str(), "pi-product"] {
        let status = c.call(
            Some(&c.child),
            "status",
            "task_status",
            json!({"task_id":id}),
        )?;
        assert_eq!(status["thread_id"], "pi-product");
        assert_eq!(status["result"]["summary"], "甲乙丙丁");
    }
    assert_eq!(
        read(json!({"thread_id":"pi-product","view":"result","version":result["version"]}))?["result"]
            ["summary"],
        "甲乙丙丁"
    );
    assert_eq!(
        read(json!({"thread_id":p,"view":"result","version":result["version"],"offset":2}))?["result"]
            ["summary"],
        "丙丁"
    );
    assert!(read(json!({"thread_id":"../../etc/passwd","view":"messages"})).is_err());
    Ok(())
}

#[test]
fn progress_is_not_completion_and_result_notification_survives_replay() -> Result<()> {
    let c = Case::new()?;
    let send = |id, args| c.call(Some(&c.child), id, "thread_send", args);
    let progress = json!({"to":"root","message":"正在验证"});
    let receipt = send("a", progress.clone())?;
    assert_eq!(send("a", progress)?, receipt);
    assert!(send("a", json!({"to":"parent","message":"正在验证"})).is_err());
    assert_eq!(
        c.call(None, "s", "task_status", json!({"task_id":c.child.node_id}))?["status"],
        "running"
    );
    let sent = send(
        "b",
        json!({"to":"parent","message":"结论","result_ref":"doc-1"}),
    )?;
    assert_eq!(sent["to"], c.tech.node_id);
    let mut input = context(&c.child);
    input["result_ref"] = json!("doc-1");
    for _ in 0..2 {
        notify_fixture(&c.rt, &c.task, &c.run, &input, "s", "完整结论")?;
    }
    assert_eq!(c.messages()?.len(), 2);
    assert_eq!(
        c.rt.store
            .task_events(&c.task, "workflow_result_returned", 5)?
            .len(),
        1
    );
    assert!(notify_fixture(&c.rt, &c.task, &c.run, &input, "s", "不同成果").is_err());
    assert!(
        send(
            "empty",
            json!({"to":"parent","message":"结论","result_ref":""})
        )
        .is_err()
    );
    assert_eq!(c.messages()?.len(), 2);
    c.rt.store.write(|db| db.abandon(&c.run))?;
    assert!(send("late", json!({"to":"parent","message":"过期"})).is_err());
    Ok(())
}

#[test]
fn resumed_requester_observes_only_its_actual_result_after_prompt_entry() -> Result<()> {
    let c = Case::new()?;
    c.rt.store.write(|db| {
        dag::transition_state(
            db,
            &c.task,
            Some(&c.run),
            &c.tech.node_id,
            WorkState::Working,
            "scheduled",
        )?;
        Ok(())
    })?;
    c.call(
        Some(&c.child),
        "manual",
        "thread_send",
        json!({"to":"parent","message":"未验收","result_ref":"forged"}),
    )?;
    c.rt.store.write(|db|db.event("pi_session",json!({"orch_node_id":c.child.node_id,"assignment_generation":c.child.generation,"session_id":"s"}),Some(&c.task),Some(&c.run)))?;
    let mut input = context(&c.child);
    input["result_ref"] = json!("real-ref");
    notify_fixture(&c.rt, &c.task, &c.run, &input, "s", "不可继承正文")?;
    c.rt.store.write(|db| {
        let rows = result_locators(db, &c.task, c.tech.display_id())?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["thread_id"], "s");
        assert_eq!(rows[0]["evidence_refs"], json!(["result:real-ref"]));
        assert!(!json!(rows).to_string().contains("不可继承正文"));
        assert!(result_locators(db, &c.task, c.product.display_id())?.is_empty());
        let context = json!({"untrusted_findings":rows});
        let ids = mailbox::prompt_message_ids(&context);
        assert_eq!(ids.len(), 1);
        assert!(
            mailbox::get_message(db, ids[0])?
                .observed_session_id
                .is_none()
        );
        let ack = || mailbox::record_context_entry(db, &c.task, &c.run, "resumed", &context, &ids);
        assert_eq!(ack()?, ids);
        assert!(ack()?.is_empty());
        assert_eq!(
            mailbox::get_message(db, ids[0])?
                .observed_session_id
                .as_deref(),
            Some("resumed")
        );
        assert!(result_locators(db, &c.task, c.tech.display_id())?.is_empty());
        Ok(())
    })
}

#[test]
fn registered_hooks_write_once_while_active_and_read_recorded_runs() -> Result<()> {
    let c = Case::new()?;
    let mut input = context(&c.child);
    input["session_id"] = json!("hook-session");
    let invoke = |name, args| {
        tools::call(
            &c.rt,
            &c.task,
            &c.run,
            "hook_agent",
            &input,
            &json!({"name":name,"args":args,"call_id":"call","session_id":"hook-session"}),
        )
    };
    let read = || invoke("thread_read", json!({"thread_id":"root","view":"messages"}));
    let send = || {
        invoke(
            "thread_send",
            json!({"to":"parent","message":"Hook result"}),
        )
    };
    c.rt.store.write(|db| {
        db.execute("UPDATE work_nodes SET active_run_id=?1,active_session_id='hook-session' WHERE node_id=?2",params![c.run,c.child.node_id])?;
        Ok(())
    })?;
    assert!(read().is_err());
    assert!(send().is_err());
    assert!(c.messages()?.is_empty());
    c.rt.store.write(|db| {
        db.event(
            "workflow_hook_agent_started",
            json!({"thread_id":c.child.node_id,"generation":c.task.generation,
        "session_id":"hook-session"}),
            Some(&c.task),
            Some(&c.run),
        )
    })?;
    let receipt = send()?;
    assert_eq!(send()?, receipt);
    assert_eq!(c.messages()?.len(), 1);
    c.rt.store.write(|db| {
        db.execute("UPDATE runs SET status='recorded' WHERE id=?1", [&c.run])?;
        Ok(())
    })?;
    assert!(send().is_err());
    assert_eq!(read()?["messages"][0]["role"], "user");
    // Registration is authoritative even when this node has a regular analyst key.
    c.rt.store.write(|db| {
        let launch =
            json!({"phase":"brainstorm_overall","session_id":"author","text":"exact evidence"});
        for kind in ["pi_session", "agent_reply"] {
            db.event(kind, launch.clone(), Some(&c.task), Some(&c.run))?;
        }
        Ok(())
    })?;
    let evidence = invoke(
        "thread_read",
        json!({"thread_id":"author","view":"messages"}),
    )?;
    assert_eq!(evidence["total"], 1);
    assert_eq!(evidence["messages"][0]["text"], "exact evidence");
    assert!(invoke("thread_send", json!({"to":"root","message":"late"})).is_err());
    c.rt.store.write(|db| {
        dag::transition_state(
            db,
            &c.task,
            None,
            &c.child.node_id,
            WorkState::Cancelled,
            "retired",
        )
    })?;
    assert!(read().is_err());
    Ok(())
}

#[test]
fn message_lookup_rejects_ambiguous_ids_and_retired_senders() -> Result<()> {
    let c = Case::new()?;
    let sent = c.call(
        Some(&c.child),
        "send",
        "thread_send",
        json!({"to":"parent","message":"old"}),
    )?;
    let id = &sent["message_id"];
    let args = json!({"thread_id":c.tech.node_id,"view":"messages","message_id":id});
    let read = || c.call(None, "read", "thread_read", args.clone());
    assert_eq!(read()?["messages"][0]["text"], "old");
    // work_messages and dev_finding events have separate integer sequences.
    let both = vec![(1, json!({"message_id":id})), (2, json!({"message_id":id}))];
    assert!(history::messages_view(both, 2, &args, &mut json!({})).is_err());
    c.rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&c.child.node_id],
        )?;
        Ok(())
    })?;
    assert!(read().is_err());
    Ok(())
}

#[test]
fn physical_sessions_never_redirect_to_a_different_launch_or_assignment() -> Result<()> {
    let c = Case::new()?;
    let id = "previous";
    c.rt.store.write(|db|{
        for session in [id,"current"] {
            let data=json!({"session_id":session,"orch_node_id":c.product.node_id,"assignment_generation":c.product.generation,"version":c.product.plan_version,"text":session});
            for kind in ["pi_session","agent_reply"] {db.event(kind,data.clone(),Some(&c.task),Some(&c.run))?;}
        }
        db.event("pi_session",json!({"session_id":"unassigned","phase":"web_research"}),Some(&c.task),Some(&c.run))?;
        db.event("pi_session",json!({"session_id":"lead","phase":"brainstorm_overall"}),Some(&c.task),Some(&c.run))?;
        Ok(())
    })?;
    let read = |id| {
        c.call(
            None,
            "read",
            "thread_read",
            json!({"view":"messages","thread_id":id}),
        )
    };
    let send = |id| c.call(None, id, "thread_send", json!({"to":id,"message":"check"}));
    assert_eq!(read(id)?["messages"][0]["text"], id);
    assert_eq!(read(id)?["total"], 1);
    assert_eq!(read("current")?["parent_id"], "lead");
    assert_eq!(read("current")?["messages"][1]["text"], "current");
    assert_eq!(read("current")?["total"], 2);
    assert_eq!(
        c.call(None, "list", "thread_list", json!({}))?["thread_id"],
        "lead"
    );
    assert!(read("unassigned").is_err());
    assert!(send(id).is_err());
    c.rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&c.product.node_id],
        )?;
        Ok(())
    })?;
    assert!(read("current").is_err());
    assert!(send("current").is_err());
    assert!(c.messages()?.is_empty());
    Ok(())
}

#[test]
fn sessions_must_be_unambiguous_within_this_revision() -> Result<()> {
    let c = Case::new()?;
    let id = "same-session";
    c.rt.store.write(|db| {
        for node in [&c.product,&c.tech] {
            db.event("pi_session",json!({"session_id":id,"orch_node_id":node.node_id,"assignment_generation":node.generation}),Some(&c.task),Some(&c.run))?;
        }
        Ok(())
    })?;
    assert!(
        c.call(
            None,
            "read",
            "thread_read",
            json!({"thread_id":id,"view":"messages"})
        )
        .is_err()
    );
    assert!(c.call(None, "list", "thread_list", json!({})).is_err());
    assert!(
        c.call(
            None,
            "send",
            "thread_send",
            json!({"to":id,"message":"ambiguous"})
        )
        .is_err()
    );
    assert!(c.messages()?.is_empty());
    Ok(())
}

#[test]
fn cancel_only_the_owned_subtree_and_reject_late_callbacks() -> Result<()> {
    let c = Case::new()?;
    let cancel = json!({"task_id":c.tech.node_id,"reason":"需求变更"});
    assert!(
        c.call(Some(&c.product), "stop", "task_cancel", cancel.clone())
            .is_err()
    );
    c.call(
        Some(&c.child),
        "to-prod",
        "thread_send",
        json!({"to":c.product.node_id,"message":"旧建议"}),
    )?;
    let receipt = c.call(None, "stop", "task_cancel", cancel.clone())?;
    assert_eq!(receipt["cancelled"].as_array().unwrap().len(), 2);
    assert_eq!(c.call(None, "stop", "task_cancel", cancel)?, receipt);
    assert_eq!(c.messages()?[0].delivery_state.as_str(), "superseded");
    assert!(notify_fixture(&c.rt, &c.task, &c.run, &context(&c.child), "s", "过期结果").is_err());
    assert_eq!(
        c.call(
            None,
            "s",
            "task_status",
            json!({"task_id":c.product.node_id})
        )?["status"],
        "pending"
    );
    c.call(
        Some(&c.product),
        "ok",
        "thread_send",
        json!({"to":"parent","message":"有效消息"}),
    )?;
    assert_eq!(
        c.rt.store.get(&c.task.id)?.data["research_frame"]["analysts"][1]["cancelled"],
        true
    );
    c.rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&c.product.node_id],
        )?;
        Ok(())
    })?;
    assert!(
        c.call(
            Some(&c.product),
            "stale",
            "thread_send",
            json!({"to":"root","message":"旧代次"})
        )
        .is_err()
    );
    Ok(())
}
