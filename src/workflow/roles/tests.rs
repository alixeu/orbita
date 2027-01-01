use super::*;
use crate::orchestration::records::canonical_digest;
use crate::settings::Settings;
use crate::workflow::{builtin as snapshot, config, validate_for_task};
use serde_json::json;

fn task(mode: TaskMode) -> Result<Task> {
    let snapshot = snapshot(mode)?;
    Ok(serde_json::from_value(json!({
        "id":"fixture", "mode":mode, "source":"local", "spec":{}, "revision":1,
        "generation":1, "phase":"plan", "ready_at":0, "created_at":0,
        "data":{"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]}
    }))?)
}

fn freeze(definition: &Value) -> Value {
    json!({"version":1,"definition":definition,"digest":canonical_digest(definition)})
}

#[test]
fn self_call_limit_follows_only_the_persisted_caller_branch() -> Result<()> {
    use crate::orchestration::{
        dag,
        model::{NodePolicy, WorkState},
    };
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    for limit in 0..=3 {
        let mut definition = snapshot(TaskMode::Brainstorming)?["definition"].clone();
        let entry = string(&definition, "entry")?.to_owned();
        if limit > 0 {
            definition["roles"][&entry]["self_call_limit"] = json!(limit);
        }
        let frozen = freeze(&definition);
        let (task, nodes) = rt.store.write(|db| {
            let initial = db.add_local_mode(&crate::brainstorming::spec_from_text(&format!("Research branch {limit}"))?,json!({"agent_workflow":frozen,"agent_workflow_digest":frozen["digest"]}),TaskMode::Brainstorming)?;
            let job = json!({"title":"Research","workflow_role":entry,"assignment_generation":0});
            let other = crate::patch(&job, json!({"workflow_role":"tech"}));
            let frame = json!({"analysts":[job,job,other]});
            let task = db.test_transition(&initial,"brainstorm_plan","framed",crate::patch(&initial.data,json!({"research_base":"base","work_state":{"step":"analyze","epoch":1,"stalled":0},"research_outline":{"scale":{"mode":"standard"}},"research_frame":frame})),json!({}))?;
            let run = db.start(&task)?;
            dag::sync_research_plan(db,&task,Some(&run),frame["analysts"].as_array().unwrap(),&[],false)?;
            let mut nodes = vec![dag::find_research_node(db,&task,"analyst-0")?.unwrap()];
            for key in ["analyst-0.0", "analyst-0.0.0"] {
                let child = dag::upsert_research_node(db,&task,Some(&run),nodes.last().unwrap(),key,"Research","Check",WorkState::Working,0,&NodePolicy::default(),None)?;
                db.execute("UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",rusqlite::params![child.node_id,json!({"assignment":job})])?;
                nodes.push(child);
            }
            Ok((task,nodes))
        })?;
        definition["roles"][&entry]["self_call_limit"] = json!(3 - limit);
        rt.store.read(|db| {
            for _ in 0..2 {
                for (depth, caller) in std::iter::once(None)
                    .chain(nodes.iter().map(Some))
                    .enumerate()
                {
                    let result = check_self_call(db, &task, caller, &entry);
                    if depth < limit {
                        result?;
                    } else {
                        assert!(result.unwrap_err().to_string().contains("self_call_limit"));
                    }
                }
                let sibling = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
                assert_eq!(
                    check_self_call(db, &task, Some(&sibling), &entry).is_ok(),
                    limit >= 2
                );
                let other = dag::find_research_node(db, &task, "analyst-2")?.unwrap();
                let indirect = check_self_call(db, &task, Some(&other), &entry);
                if limit == 0 {
                    assert!(
                        indirect
                            .unwrap_err()
                            .to_string()
                            .contains("self_call_limit")
                    );
                } else {
                    assert_eq!(indirect?, limit as u64 - 1);
                }
                check_self_call(db, &task, nodes.last(), "tech")?;
            }
            Ok(())
        })?;
        // A different role between two occurrences must not reset the budget.
        rt.store.write(|db| {
            db.execute(
                "UPDATE work_nodes SET context_spec_json=json_set(context_spec_json,'$.assignment.workflow_role','tech') WHERE node_id=?1",
                [&nodes[1].node_id],
            )?;
            let result = check_self_call(db, &task, nodes.last(), &entry);
            if limit == 3 {
                assert_eq!(result?, 0);
            } else {
                assert!(result.unwrap_err().to_string().contains("self_call_limit"));
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn settings() -> Result<Settings> {
    let project = tempfile::tempdir()?;
    Settings::from_text(
        "[pi]\nmodel='fixture/basic'\n[checks.unit]\nargv=['/usr/bin/true']",
        project.path(),
    )
}

#[test]
fn drafts_are_portable_but_formal_delivery_requires_real_project_gates() -> Result<()> {
    let settings = settings()?;
    let draft = freeze(
        &json!({"name":"brainstorming","entry":"host","roles":{"host":{"prompt":"Write a proposal"}}}),
    );
    config::definition(&draft)?;
    assert!(validate_for_task(&draft, TaskMode::Brainstorming, &settings).is_err());
    for mode in [TaskMode::Brainstorming, TaskMode::Development] {
        let snapshot = snapshot(mode)?;
        validate_for_task(&snapshot, mode, &settings)?;
        let mut definition = snapshot["definition"].clone();
        let id = string(&definition, "entry")?.to_owned();
        for model in ["default", "fixture/basic", "review"] {
            definition["roles"][&id]["model"] = json!(model);
            validate_for_task(&freeze(&definition), mode, &settings)?;
        }
        definition["roles"][&id]["model"] = json!("unconfigured/selector");
        assert!(
            validate_for_task(&freeze(&definition), mode, &settings)
                .unwrap_err()
                .to_string()
                .contains(".model")
        );
    }
    Ok(())
}

#[test]
fn custom_names_do_not_override_modes_or_delivery_gates() -> Result<()> {
    let settings = settings()?;
    for (mode, display_name) in [
        (TaskMode::Development, "brainstorming"),
        (TaskMode::Brainstorming, "development"),
    ] {
        let mut renamed = snapshot(mode)?["definition"].take();
        renamed["name"] = json!(display_name);
        assert_eq!(crate::workflow::delivery_mode(&renamed)?, mode);
        validate_for_task(&freeze(&renamed), mode, &settings)?;
    }
    let mut definition = snapshot(TaskMode::Development)?["definition"].take();
    definition["name"] = json!("prototype");
    let verify = |definition: &Value, mode| validate_for_task(&freeze(definition), mode, &settings);
    verify(&definition, TaskMode::Development)?;
    assert!(verify(&definition, TaskMode::Brainstorming).is_err());
    let review = json!({"handler":"agent:code_reviewer"});
    for steps in [
        json!([{"handler":"run_checks"}]),
        json!([{"handler":"run_checks"},{"handler":"agent:developer"}]),
        json!([{"handler":"run_checks"},{"handler":"github_sync"},review]),
    ] {
        definition["roles"]["developer"]["hooks"]["after_agent"] = steps;
        assert_eq!(
            crate::workflow::delivery_mode(&definition)?,
            TaskMode::Development
        );
        assert!(verify(&definition, TaskMode::Development).is_err());
    }
    // The implementer's check never selects development for a document entry.
    definition["roles"]["developer"]["hooks"]["after_agent"] = json!([review]);
    assert_eq!(
        crate::workflow::delivery_mode(&definition)?,
        TaskMode::Brainstorming
    );
    for mode in [TaskMode::Brainstorming, TaskMode::Development] {
        assert!(verify(&definition, mode).is_err());
    }
    definition["roles"]["implementer"]["hooks"] = json!({});
    verify(&definition, TaskMode::Brainstorming)?;
    assert!(verify(&definition, TaskMode::Development).is_err());
    Ok(())
}

#[test]
fn native_search_requires_a_public_assignment_and_compatible_hooks() -> Result<()> {
    let settings = settings()?;
    let mode = TaskMode::Development;
    let definition = snapshot(mode)?["definition"].take();
    let native = &definition["roles"]["web_researcher"];
    let verify = |updated: &Value| validate_for_task(&freeze(updated), mode, &settings);
    let mut updated = definition.clone();
    updated["roles"]["sources"] = native.clone();
    verify(&updated)?;
    updated["roles"]["sources"]["hooks"]["after_agent"] = json!([]);
    verify(&updated)?;
    for model in ["default", "fixture/basic", "web_researcher", "review"] {
        updated["roles"]["sources"]["model"] = json!(model);
        verify(&updated)?;
        assert!(uses_native_search(&updated["roles"]["sources"]));
        updated["roles"]["sources"]["hooks"] = json!({});
        updated["roles"]["sources"]["web_search"] = json!(false);
        verify(&updated)?;
        assert!(!uses_native_search(&updated["roles"]["sources"]));
        updated["roles"]["sources"] = native.clone();
    }
    updated["roles"]["sources"]
        .as_object_mut()
        .unwrap()
        .remove("web_search");
    assert!(
        verify(&updated)
            .unwrap_err()
            .to_string()
            .contains("collect_citations")
    );

    let mut named = definition.clone();
    named["roles"]["github_editor"] = native.clone();
    verify(&named)?;
    for id in ["developer", "implementer", "code_reviewer"] {
        let mut invalid = definition.clone();
        invalid["roles"][id]["web_search"] = json!(true);
        assert!(
            verify(&invalid)
                .unwrap_err()
                .to_string()
                .contains("web search"),
            "{id}"
        );
    }
    let mut invalid = definition.clone();
    invalid["hooks"]["before_workflow"] = json!([{"handler":"agent:implementer"}]);
    assert!(
        verify(&invalid)
            .unwrap_err()
            .to_string()
            .contains("run_checks")
    );
    invalid = definition.clone();
    invalid["hooks"]["after_workflow"] = json!([{"handler":"agent:web_researcher", "async":true}]);
    assert!(
        verify(&invalid)
            .unwrap_err()
            .to_string()
            .contains("agent:web_researcher")
    );
    Ok(())
}

#[test]
fn cached_bindings_cannot_retarget_source_or_review_inputs() -> Result<()> {
    let mut saved = task(TaskMode::Development)?;
    saved.data["workspace_lifecycle"] = json!(2);
    saved.fingerprint = Some("origin".into());
    saved.data["workflow_source"] = json!({"task_id":"original"});
    saved.data["review_input"] = json!({"digest":"original"});
    let matches = |task: &Task| crate::workflow::same_binding(&saved, task);
    assert!(matches(&saved));
    for field in ["workflow_source", "review_input"] {
        let mut changed = saved.clone();
        changed.data[field] = json!({"digest":"changed"});
        assert!(!matches(&changed));
        changed.data.as_object_mut().unwrap().remove(field);
        assert!(!matches(&changed));
    }
    let mut changed = saved.clone();
    changed.fingerprint = None;
    assert!(!matches(&changed));
    Ok(())
}

#[test]
fn before_workflow_sample_requires_a_source_session_at_admission() -> Result<()> {
    let settings = settings()?;
    for mode in [TaskMode::Development, TaskMode::Brainstorming] {
        let mut definition = snapshot(mode)?["definition"].take();
        for step in [
            json!({"handler":"sample","prompt":"Check"}),
            json!({"handler":"sample","prompt":"Check","async":false}),
            json!({"handler":"sample","prompt":"Check","async":true}),
        ] {
            definition["hooks"]["before_workflow"] = json!([{"handler":"github_sync"}, step]);
            let draft = freeze(&definition);
            config::definition(&draft)?;
            let error = validate_for_task(&draft, mode, &settings)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("hooks.before_workflow[1]") && error.contains("source Pi session"),
                "{error}"
            );
        }
    }
    Ok(())
}

#[test]
fn native_tail_cannot_be_skipped_reordered_or_extended() -> Result<()> {
    let settings = settings()?;
    let mode = TaskMode::Development;
    let mut definition = snapshot(mode)?["definition"].take();
    let verify = |steps: Value| -> Result<()> {
        let mut updated = definition.clone();
        updated["roles"]["developer"]["hooks"]["after_agent"] = steps;
        validate_for_task(&freeze(&updated), mode, &settings)
    };
    let check = json!({"handler":"run_checks"});
    let review = json!({"handler":"agent:code_reviewer"});
    let extra = json!({"handler":"agent:researcher"});
    let background = json!({"handler":"github_sync","async":true});
    verify(json!([extra, check, review]))?;
    verify(json!([check, extra]))?;
    for steps in [
        json!([review]),
        json!([review, check]),
        json!([check, {"handler":"agent:developer"}]),
        json!([check, {"handler":"agent:implementer"}]),
        json!([extra, check, extra]),
        json!([check, extra, review]),
        json!([check, review, background]),
        json!([check, background, review]),
        json!([check, check, review]),
        json!([review, check, review]),
        json!([check,{"handler":"agent:code_reviewer","async":true}]),
        json!([{"handler":"run_checks","async":true},review]),
    ] {
        assert!(verify(steps.clone()).is_err(), "{steps}");
    }
    definition["roles"]["implementer"]["hooks"]["after_agent"] = json!([check, extra]);
    assert!(validate_for_task(&freeze(&definition), mode, &settings).is_err());
    Ok(())
}

#[test]
fn workflow_roles_follow_the_assignment_and_protect_independent_review() -> Result<()> {
    let mut owner = task(TaskMode::Brainstorming)?;
    let lookup = |phase, context: Value| resolve(&owner, phase, &context);
    for phase in ["brainstorm_overall", "brainstorm_synthesize"] {
        assert_eq!(lookup(phase, json!({}))?.as_deref(), Some("host"));
    }
    for phase in [
        "research_supervise",
        "consult_planner",
        "telegram_btw",
        "branch_name",
    ] {
        assert!(lookup(phase, json!({"workflow_role":"host"}))?.is_none());
    }
    for (phase, context, expected) in [
        (
            "research_analyze",
            json!({"workflow_role":"tech","role_model":"critic"}),
            "tech",
        ),
        (
            "research_analyze",
            json!({"assignment":{"role":"critic"},"role_model":"analyst"}),
            "critic",
        ),
        (
            "hook_agent",
            json!({"workflow_role":"engineer"}),
            "engineer",
        ),
        (
            "web_research",
            json!({"workflow_role":"web_researcher"}),
            "web_researcher",
        ),
        ("web_researcher", json!({"workflow_role":"tech"}), "tech"),
        (
            "github_editor",
            json!({"workflow_role":"engineer"}),
            "engineer",
        ),
        (
            "brainstorm_verify",
            json!({"workflow_role":"host"}),
            "reviewer",
        ),
    ] {
        assert_eq!(lookup(phase, context)?.as_deref(), Some(expected));
    }
    assert!(
        lookup(
            "research_analyze",
            json!({"assignment":{"workflow_role":null,"role":"researcher"}})
        )?
        .is_none()
    );
    for phase in [
        "research_analyze",
        "web_research",
        "web_researcher",
        "github_editor",
    ] {
        assert!(lookup(phase, json!({"role_model":"tech","role_id":"critic"}))?.is_none());
        assert!(lookup(phase, json!({"workflow_role":"missing"})).is_err());
    }
    assert_eq!(
        lookup(
            "research_analyze",
            json!({"assignment":{"workflow_role":"engineer"}, "role_id":"tech"})
        )?
        .as_deref(),
        Some("engineer")
    );
    let mut definition = owner.data["agent_workflow"]["definition"].clone();
    definition["roles"]["independent"] = definition["roles"]["reviewer"].clone();
    definition["roles"]["host"]["hooks"]["after_agent"] =
        json!([{"handler":"agent:critic"},{"handler":"agent:independent"}]);
    let snapshot = freeze(&definition);
    validate_for_task(&snapshot, owner.mode, &settings()?)?;
    owner.data = json!({"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]});
    assert_eq!(
        resolve(&owner, "brainstorm_verify", &Value::Null)?.as_deref(),
        Some("independent")
    );
    Ok(())
}

#[test]
fn generic_assistant_does_not_inherit_the_entry_and_missing_bindings_fail_closed() -> Result<()> {
    let mut owner = task(TaskMode::Development)?;
    assert_eq!(
        resolve(&owner, "implement", &Value::Null)?.as_deref(),
        Some("developer")
    );
    owner.parent_id = Some("parent".into());
    owner.data["implementation_role"] = json!("implementer");
    assert!(resolve(&owner, "plan", &Value::Null)?.is_none());
    owner.data["workflow_role"] = json!("implementer");
    assert_eq!(
        resolve(&owner, "plan", &Value::Null)?.as_deref(),
        Some("implementer")
    );
    owner.data["workflow_role"] = Value::Null;
    assert!(resolve(&owner, "implement", &json!({"workflow_role":"implementer"}))?.is_none());
    assert_eq!(
        resolve(&owner, "review", &Value::Null)?.as_deref(),
        Some("code_reviewer")
    );
    for invalid in [json!("changed"), Value::Null, json!(1)] {
        owner.data["agent_workflow_digest"] = invalid;
        assert!(task_definition(&owner).is_err());
    }
    for data in [
        json!({"agent_workflow_digest":"lost"}),
        json!({"workflow_source_thread":"original"}),
        json!({"agent_workflow":null}),
    ] {
        owner.data = data;
        assert!(task_definition(&owner).is_err());
    }
    for data in [json!({}), json!({"source_thread":"ordinary"})] {
        owner.data = data;
        assert!(task_definition(&owner).is_err());
        assert!(resolve(&owner, "review", &Value::Null).is_err());
    }
    Ok(())
}
