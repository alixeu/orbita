use super::*;

#[test]
fn self_call_limit_is_enforced_when_splitting_development_tasks() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let mut definition = builtin(TaskMode::Development)?["definition"].clone();
    let entry = string(&definition, "entry")?.to_owned();
    definition["roles"][&entry]["self_call_limit"] = json!(1);
    let snapshot = crate::workflow::template::parse(&definition.to_string())?;
    let spec = crate::settings::spec_from_text;
    let fields = json!({"base":"input","policy":"p","plan":"Integrate"});
    let child = store.write(|db| {
        let root = db.add_local(&spec("Implement handling")?, json!({"agent_workflow":snapshot}))?;
        let job = crate::patch(&spec("Build adapter")?, json!({
            "role":entry,"delegation_risk":"cross_domain","delegation_reason":"Verify protocol","paths":["src/adapter.rs"]
        }));
        let root = db.split_task(&root, &[job, spec("Write docs")?], fields.clone(), json!({}), &db.start(&root)?)?;
        db.get(string(&root.data, "active_child")?)
    })?;
    let denied = store
        .write(|db| {
            let job = crate::patch(&spec("Check protocol")?, json!({"role":entry}));
            db.split_task(
                &child,
                &[spec("Prepare report")?, job],
                fields,
                json!({}),
                &db.start(&child)?,
            )
        })
        .unwrap_err();
    assert!(
        denied.to_string().contains("self_call_limit=1"),
        "{denied:#}"
    );
    assert_eq!(store.get(&child.id)?, child);
    Ok(())
}

#[test]
fn self_call_limit_survives_an_unbound_helper_and_rejects_stale_callers() -> Result<()> {
    let case = Case::new()?;
    case.rt.store.read(|db| {
        let check = |node: &WorkNode, target| {
            crate::workflow::roles::check_self_call(db, &case.task, Some(node), target)
        };
        // The helper's display role is tech, but its actual workflow binding is null.
        assert_eq!(workflow_role(db, &case.task, &case.child)?, None);
        let denied = check(&case.child, "tech").unwrap_err();
        assert!(
            denied.to_string().contains("self_call_limit=0"),
            "{denied:#}"
        );
        check(&case.child, "product")?;
        let mut stale = case.child.clone();
        stale.generation += 1;
        assert!(check(&stale, "product").is_err());
        Ok(())
    })
}

#[test]
fn implementation_contacts_the_bound_researcher_and_rejects_retired_requests() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let snapshot = builtin(TaskMode::Development)?;
    let prepare = |db: &Db<'_>| -> Result<_> {
        let spec = crate::settings::spec_from_text;
        let owner = db.add_local(
            &spec("Deliver the adapter")?,
            json!({"agent_workflow":snapshot}),
        )?;
        let jobs = json!([{"title":"Verify constraints","role":"researcher","workflow_role":"researcher","assignment_generation":0}]);
        let mut data = crate::patch(
            &owner.data,
            json!({"work_version":2,"research_base":"base","research_frame":{"analysts":jobs}}),
        );
        workflow::State::initial().store_into(&mut data);
        let owner = db.test_transition(&owner, "plan", "research_assigned", data, json!({}))?;
        let run = db.start(&owner)?;
        dag::sync_research_plan(db, &owner, Some(&run), jobs.as_array().unwrap(), &[], false)?;
        let researcher = dag::find_research_node(db, &owner, "analyst-0")?.unwrap();
        let researcher = dag::transition_state(
            db,
            &owner,
            Some(&run),
            &researcher.node_id,
            WorkState::WaitingForChildren,
            "delegated",
        )?;
        db.event("agent_reply",json!({"orch_node_id":researcher.node_id,"assignment_generation":researcher.generation,"text":"Preserve existing fields"}),Some(&owner),Some(&run))?;
        let id = crate::id();
        let thread = format!("n_{id}");
        let receipt = json!({"task_id":id,"thread_id":thread,"mode":"async"});
        let request = dag::upsert_assignment(
            db,
            &owner,
            Some(&run),
            &researcher,
            dag::Assignment {
                node_key: "analyst-0.0",
                title: "Build",
                brief: "Implement protocol",
                state: WorkState::WaitingForParent,
                generation: researcher.generation,
                policy: &NodePolicy::default(),
                result: None,
                thread_id: Some(&thread),
            },
        )?;
        let saved = json!({"requester_id":researcher.node_id,"implementation":true,"epoch":workflow::State::load(&owner.data)?.epoch,
            "assignment":{"role":"implementer","workflow_role":"implementer","assignment_generation":request.generation,"delegation":receipt}});
        db.execute(
            "UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",
            params![request.node_id, saved],
        )?;
        let job = crate::patch(
            &spec("Implement protocol")?,
            json!({"role":"implementer","delegation":receipt}),
        );
        let owner=db.split_task(&owner,&[job],json!({"base":"base","policy":"p","plan":"Deliver","research_implementations":[thread]}),json!({}),&run)?;
        let child = db.get(&id)?;
        let run = db.start(&child)?;
        Ok((owner, child, run, researcher, request))
    };
    let (owner, child, run, researcher, request) = rt.store.write(prepare)?;
    let call = |id: &str, name: &str, args: Value| {
        tools::call(
            &rt,
            &child,
            &run,
            "plan",
            &json!({}),
            &json!({"name":name,"args":args,"session_id":"implementation","call_id":id}),
        )
    };
    let read = |id: &str| {
        call(
            "read",
            "thread_read",
            json!({"thread_id":id,"view":"messages"}),
        )
    };
    for id in ["parent", researcher.node_id.as_str()] {
        let view = read(id)?;
        assert_eq!(view["thread_id"], researcher.node_id);
        assert_eq!(view["role"], "researcher");
        assert!(
            crate::array_items(&view["messages"]).any(|m| m["text"] == "Preserve existing fields")
        );
        let filtered = call("list", "thread_list", json!({"task_id":id}))?;
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["threads"][0]["thread_id"], researcher.node_id);
    }
    assert_eq!(read("root")?["source"]["task_id"], owner.id);
    assert_eq!(read(&request.node_id)?["task_id"], child.id);
    assert_ne!(request.title, child.spec["title"]);
    rt.store.read(|db| {
        for alias in [&request.node_id, &child.id] {
            let page = history::read(
                db,
                &owner,
                &researcher,
                &json!({"thread_id":alias,"view":"result"}),
            )?;
            assert_eq!(page["title"], child.spec["title"]);
            assert_eq!(page["role"], "implementer");
            assert_eq!(page["task_id"], child.id);
            assert_eq!(page["source"]["task_id"], owner.id);
            assert_eq!(page["source"]["revision"], owner.revision);
            assert_eq!(page["source"]["thread_id"], request.node_id);
            assert_eq!(page["source"]["generation"], request.generation);
            assert!(page["result"].is_null());
        }
        Ok(())
    })?;
    let send = |key: &str| {
        call(
            key,
            "thread_send",
            json!({"to":"parent","message":"Ready to check"}),
        )
    };
    let receipt = send("progress")?;
    assert_eq!(send("progress")?, receipt);
    assert_eq!(receipt["to"], researcher.node_id);
    assert_eq!(receipt["delivery"], "queued");
    let id = receipt["message_id"].as_i64().unwrap();
    for alias in [&request.node_id, &child.id] {
        let view = read(alias)?;
        assert_eq!(view["thread_id"], request.node_id);
        assert_eq!(view["role"], "implementer");
        assert!(
            crate::array_items(&view["messages"])
                .any(|m| m["message_id"] == id && m["text"] == "Ready to check")
        );
    }
    rt.store.write(|db|{
        db.event("pi_session",json!({"session_id":"implementation","phase":"implement"}),Some(&child),Some(&run))?;
        db.event("pi_session",json!({"session_id":"research-session","orch_node_id":researcher.node_id,"assignment_generation":researcher.generation}),Some(&owner),None)?;
        Ok(())
    })?;
    assert_eq!(read("research-session")?["thread_id"], "research-session");
    let parent = call(
        "parent-status",
        "task_status",
        json!({"task_id":"research-session"}),
    )?;
    assert_eq!(parent["children"][0]["thread_id"], "implementation");
    assert_eq!(parent["children"][0]["task_id"], child.id);
    for alias in [&request.node_id, &child.id, "implementation"] {
        let status = call("status", "task_status", json!({"task_id":alias}))?;
        assert_eq!(status["thread_id"], "implementation");
        assert_eq!(status["parent_id"], "research-session");
        assert_eq!(status["task_id"], child.id);
    }
    rt.store.read(|db| {
        let pending = result_locators(db, &owner, researcher.display_id())?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["message_id"], id);
        assert_eq!(pending[0]["workflow_progress"], true);
        assert_eq!(pending[0]["thread_id"], "implementation");
        assert_eq!(pending[0]["summary"], "Ready to check");
        assert!(result_locators(db, &owner, "research_lead")?.is_empty());
        assert!(mailbox::get_message(db, id)?.observed_session_id.is_none());
        assert!(
            db.task_events(&owner, "workflow_result_returned", 10)?
                .is_empty()
        );
        Ok(())
    })?;
    for (index, change) in ["generation=generation+1", "work_state='cancelled'"]
        .iter()
        .enumerate()
    {
        rt.store.write(|db| {
            db.execute(
                &format!("UPDATE work_nodes SET {change} WHERE node_id=?1"),
                [&request.node_id],
            )?;
            Ok(())
        })?;
        assert!(read("parent").is_err());
        assert!(read(&researcher.node_id).is_err());
        assert!(read("research-session").is_err());
        assert!(send(&format!("late-{index}")).is_err());
        rt.store.write(|db| {
            assert!(result_locators(db, &owner, researcher.display_id())?.is_empty());
            db.execute(
                "UPDATE work_nodes SET generation=?2,work_state='waiting_for_parent' WHERE node_id=?1",
                params![request.node_id,request.generation],
            )?;
            Ok(())
        })?;
    }
    let (parent_run, unrelated) = rt.store.write(|db| {
        db.abandon(&run)?;
        db.execute(
            "UPDATE tasks SET phase='cancelled' WHERE id=?1",
            [&child.id],
        )?;
        assert!(result_locators(db, &owner, researcher.display_id())?.is_empty());
        db.execute(
            "UPDATE tasks SET phase=?2 WHERE id=?1",
            params![child.id, child.phase],
        )?;
        // Exercise mailbox observation independently of implementation approval.
        // A plan reset would retire this still-unapproved child.
        let resumed = db.get(&owner.id)?;
        let run = db.start(&resumed)?;
        dag::transition_state(
            db,
            &resumed,
            Some(&run),
            &researcher.node_id,
            WorkState::Working,
            "scheduled",
        )?;
        // Even a dev_finding pointing at the requester is not an upward
        // work_message. A reply must stay on the verified mailbox channel.
        let event = db.event(
            "dev_finding",
            json!({"recipient":researcher.node_id,
            "recipient_revision":owner.revision,"message":"other channel"}),
            Some(&child),
            None,
        )?;
        Ok((run, event))
    })?;
    let answer = |ctx: Value, to: &str, reply: i64, key: &str| {
        tools::call(
            &rt,
            &owner,
            &parent_run,
            "research_analyze",
            &ctx,
            &json!({"name":"thread_send","session_id":"research-session","call_id":key,
            "args":{"to":to,"reply_to":reply,"message":"Keep compatibility"}}),
        )
    };
    assert!(answer(json!({}), &child.id, id, "wrong-requester").is_err());
    assert!(answer(context(&researcher), &child.id, unrelated, "other-channel").is_err());
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_messages SET sender_generation=sender_generation+1 WHERE id=?1",
            [id],
        )?;
        Ok(())
    })?;
    assert!(answer(context(&researcher), &request.node_id, id, "old-generation").is_err());
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_messages SET sender_generation=?2 WHERE id=?1",
            params![id, request.generation],
        )?;
        Ok(())
    })?;
    let reply = answer(context(&researcher), "implementation", id, "reply")?;
    assert_eq!(
        reply,
        answer(context(&researcher), "implementation", id, "reply")?
    );
    assert_eq!(reply["delivery"], "queued");
    assert_eq!(reply["to"], "implementation");
    let reply_id = reply["message_id"].as_i64().unwrap();
    assert!(
        answer(
            context(&researcher),
            &request.node_id,
            reply_id,
            "wrong-direction"
        )
        .is_err()
    );
    rt.store.write(|db| {
        let resumed = db.get(&owner.id)?;
        let run = parent_run.clone();
        let root = development::registered_root(db, &child)?.unwrap();
        for (task, source, alias) in [
            (&owner, &researcher, &request.node_id),
            (&child, &root, &researcher.node_id),
        ] {
            let view = history::read(
                db,
                task,
                source,
                &json!({"thread_id":alias,"view":"messages","message_id":reply_id}),
            )?;
            assert_eq!(view["total"], 1);
            let row = &view["messages"][0];
            assert_eq!(row["sender"], "research-session");
            assert_eq!(row["recipient"], "implementation");
            assert_eq!(row["reply_to"], id);
            assert_eq!(row["text"], "Keep compatibility");
        }
        // Before the first implementation tool call there may be no root in
        // the child's DAG. A queued reply still belongs to that thread.
        let mut view = json!({});
        history::messages_page(
            db,
            &child,
            None,
            None,
            &json!({"message_id":reply_id}),
            &mut view,
        )?;
        assert_eq!(view["messages"][0]["text"], "Keep compatibility");
        let pending = result_locators(db, &resumed, researcher.display_id())?;
        assert_eq!(pending.len(), 1);
        let prompt = json!({"untrusted_findings":pending});
        let ids = mailbox::prompt_message_ids(&prompt);
        assert_eq!(ids, vec![id]);
        assert!(mailbox::get_message(db, id)?.observed_session_id.is_none());
        let observed =
            mailbox::record_context_entry(db, &resumed, &run, "research-session", &prompt, &ids)?;
        assert_eq!(observed, ids);
        assert!(result_locators(db, &resumed, researcher.display_id())?.is_empty());
        assert_eq!(
            mailbox::get_message(db, id)?.observed_session_id.as_deref(),
            Some("research-session")
        );
        assert!(
            db.task_events(&resumed, "workflow_result_returned", 10)?
                .is_empty()
        );
        db.abandon(&run)?;
        let child_run = db.start(&child)?;
        let queued = development_inbox(db, &child)?;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0]["message_id"], reply_id);
        let prompt = json!({"untrusted_development_messages":queued});
        assert!(
            mailbox::get_message(db, reply_id)?
                .observed_session_id
                .is_none()
        );
        observe_development(db, &child, &child_run, "implementation-2", &prompt)?;
        assert!(development_inbox(db, &child)?.is_empty());
        assert_eq!(
            mailbox::get_message(db, reply_id)?
                .observed_session_id
                .as_deref(),
            Some("implementation-2")
        );
        Ok(())
    })
}
