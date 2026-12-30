use super::*;
use crate::brainstorming::{document_digest, local_actor, test_delivery};
use crate::store::{TaskMode, decision_block};
use crate::test_support::{init_repo, local_runtime};
use crate::workspace::git_text;
use std::fs;
use tempfile::tempdir;

const CONFIG: &str = "[project]\nallowed_paths=['src/**']\n[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n";

fn token(cards: &[Value], label: &str) -> String {
    let card = cards
        .iter()
        .find(|item| item["label"] == label)
        .unwrap_or_else(|| panic!("missing {label}: {cards:?}"));
    assert_eq!(card.as_object().unwrap().len(), 5);
    assert!(card["detail"].is_string() && card["confirm"].is_boolean());
    let id = card["token"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    id.to_owned()
}

fn deliver(db: &Db<'_>, task: &Task, base: &str) -> Result<Task> {
    let manifest =
        json!({"format":1,"base":base,"summary":"使用说明","paths":["guide.md"],"citations":[]});
    let documents = json!({"guide.md":"# 使用说明\n请先核对回执。\n", "loop-manifest.json":manifest.to_string()});
    let prompt = json!({"kind":"final","id":"request","version":1,"documents":documents,"digest":document_digest(&documents)?});
    test_delivery(db, task, &prompt)
}

#[test]
fn final_on_done_uses_live_receipts_once_and_never_infers_a_handoff() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt
        .store
        .write(|db| deliver(db, &db.add_topic("整理使用说明")?, &"a".repeat(40)))?;
    assert_eq!(task.phase, "done");
    let cards = list(&rt, &task.id)?;
    assert_eq!(cards.len(), 4);
    assert!(cards.iter().all(|card| card["input"] != "workflow"));
    let approve = token(&cards, "批准并归档");
    let defer = token(&cards, "暂缓决定");
    assert!(apply(&rt, &task.id, "批准并归档", &json!({})).is_err());
    assert!(apply(&rt, &task.id, &approve, &json!({"actor":local_actor()?})).is_err());
    assert_eq!(rt.store.get(&task.id)?, task);
    let current = apply(&rt, &task.id, &defer, &json!({}))?;
    assert_eq!(current.phase, "done");
    assert!(apply(&rt, &task.id, &approve, &json!({})).is_err());
    let approve = token(&list(&rt, &task.id)?, "批准并归档");
    let approved = apply(&rt, &task.id, &approve, &json!({"text":"核对完毕"}))?;
    assert_eq!(approved.id, task.id);
    assert_eq!(approved.phase, "brainstorm_export");
    assert_eq!(
        approved.data["brainstorm_decision"]["actor"],
        local_actor()?
    );
    assert_eq!(approved.data["brainstorm_decision"]["reason"], "核对完毕");
    assert!(approved.data["apply_authorization"].is_null());
    assert!(apply(&rt, &task.id, &approve, &json!({})).is_err());
    rt.store
        .read(|db| db.brainstorm_approved_version(&approved, 1))?;
    Ok(())
}

#[test]
fn only_the_current_local_owner_can_act_on_the_exact_request() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| {
        let request = json!({"kind":"direction","id":"one","version":1,"question":"选择方案",
            "options":{"X":{"title":"方案甲","detail":"说明一"},"Y":{"title":"方案甲","detail":"说明二"}}});
        db.patch_task(&db.add_topic("选择方案")?, "brainstorm_wait", "work_step", json!({"brainstorm_prompt":request}), json!({}))
    })?;
    let cards = list(&rt, &task.id)?;
    let choose = token(&cards, "Y · 方案甲");
    assert_ne!(choose, token(&cards, "X · 方案甲"));
    for (field, replacement) in [
        ("brainstorm_owner", json!(-1)),
        ("brainstorm_channel", json!("telegram")),
        ("workspace_lifecycle", json!(1)),
        ("agent_workflow_digest", json!("bad")),
        (
            "brainstorm_prompt",
            crate::patch(&task.data["brainstorm_prompt"], json!({"id":"two"})),
        ),
    ] {
        let replace = |value: &Value| {
            rt.store.write(|db| {
                db.execute(
                    "UPDATE tasks SET data=json_set(data,?2,json(?3)) WHERE id=?1",
                    rusqlite::params![task.id, format!("$.{field}"), value],
                )?;
                Ok(())
            })
        };
        replace(&replacement)?;
        if field != "brainstorm_prompt" {
            assert!(list(&rt, &task.id)?.is_empty());
        }
        assert!(apply(&rt, &task.id, &choose, &json!({})).is_err());
        replace(&task.data[field])?;
    }
    rt.store
        .write(|db| Ok(db.execute("UPDATE tasks SET source='telegram' WHERE id=?", [&task.id])?))?;
    assert!(list(&rt, &task.id)?.is_empty());
    assert!(apply(&rt, &task.id, &choose, &json!({})).is_err());
    rt.store
        .write(|db| Ok(db.execute("UPDATE tasks SET source='local' WHERE id=?", [&task.id])?))?;
    let result = apply(&rt, &task.id, &choose, &json!({}))?;
    assert_eq!(result.data["brainstorm_decision"]["choice"], "Y");
    assert_eq!(
        result.data["brainstorm_decision"]["selected"]["detail"],
        "说明二"
    );
    Ok(())
}

#[test]
fn scope_grants_require_current_conditions_and_leave_acceptance_to_review() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| {
        let issues = json!([{"receipt_id":"r1","waivable":true,"status":"needs_user","body":{"actual":"缩小范围"}}]);
        let goals = json!([{"id":"g1","text":"完整范围","status":"pending_tradeoff"}]);
        let prompt = json!({
            "kind":"coverage","id":"scope","version":1,"question":"是否缩小范围？",
            "issues":issues,"goals":goals,"options":{"accept":{}},"reason_optional":false
        });
        db.patch_task(
            &db.add_topic("范围确认")?, "brainstorm_wait", "brainstorm_coverage_pending",
            json!({"brainstorm_prompt":prompt,"brainstorm_goals":goals,"brainstorm_issues":issues}),
            json!({})
        )
    })?;
    let accept = token(&list(&rt, &task.id)?, "接受所列范围变更");
    assert!(apply(&rt, &task.id, &accept, &json!({})).is_err());
    let updated = apply(&rt, &task.id, &accept, &json!({"text":"同意列明的变更"}))?;
    assert_eq!(
        updated.data["brainstorm_issues"][0]["status"],
        "accepted_change"
    );
    assert_eq!(updated.data["brainstorm_host_recheck"], true);
    assert_eq!(updated.phase, "brainstorm_plan");
    Ok(())
}

#[test]
fn scope_and_scout_use_operator_receipts_without_impersonating_telegram() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| {
        let task = db.add_description("核对范围")?;
        let block = decision_block(
            "review",
            task.revision,
            "选择范围",
            json!({"A":"Keep","B":"Accept"}),
            "task",
        );
        let mut fields = json!({"block":block,"candidate":"head"});
        fields["development_scope_requests"][string(&block["decision"], "id")?] =
            json!({"head":"head","receipts":{}});
        db.patch_task(
            &task,
            "blocked",
            "decision_requested",
            fields,
            block["decision"].clone(),
        )
    })?;
    let cards = list(&rt, &task.id)?;
    assert_eq!(cards.len(), 3);
    let accept = token(&cards, "接受所列变更并复核");
    assert!(apply(&rt, &task.id, &accept, &json!({"text":"伪造"})).is_err());
    let updated = apply(&rt, &task.id, &accept, &json!({}))?;
    assert_eq!(updated.phase, "review");
    assert_eq!(updated.data["decision"]["choice"], "B");
    assert_eq!(updated.data["decision"]["text"], "Accept");
    let scout = rt.store.write(|db| {
        let (scout, _) = db.add(
            &task.spec,
            "scout",
            None,
            None,
            None,
            json!({"agent_workflow":task.data["agent_workflow"]}),
        )?;
        Ok(scout)
    })?;
    let cards = list(&rt, &scout.id)?;
    assert_eq!(cards.len(), 3);
    let input = token(&cards, "补充说明并开始处理");
    let updated = apply(&rt, &scout.id, &input, &json!({"text":"核对签名"}))?;
    assert_eq!(updated.data["scout_notes"], "核对签名");
    assert!(!rt.store.read(|db| db.scout_needs_approval(&updated))?);
    let events = rt.store.task_events(&updated, "decision_answered", 5)?;
    assert_eq!(events.len(), 1);
    assert!(events[0]["data"]["operator_id"].is_null());
    assert!(apply(&rt, &scout.id, &token(&cards, "不处理"), &json!({})).is_err());
    Ok(())
}

#[test]
fn retry_replan_and_revision_are_distinct_and_pinned_to_the_snapshot() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    for label in ["重新检查同一候选", "重新规划", "修订任务目标"] {
        let task = rt.store.write(|db| {
            let mut spec = TaskMode::Development.spec_from_text(label)?;
            spec["acceptance_criteria"] = json!("原有验收要求");
            let task = db.add_local(&spec, json!({}))?;
            let block = json!({"reason":"check_environment_unavailable","resume":"check"});
            db.patch_task(
                &task,
                "blocked",
                "check_failed",
                json!({"candidate":"head","block":block}),
                json!({}),
            )
        })?;
        let cards = list(&rt, &task.id)?;
        let selected = token(&cards, label);
        let input = if label == "修订任务目标" {
            json!({"text":"新目标"})
        } else {
            json!({})
        };
        let updated = apply(&rt, &task.id, &selected, &input)?;
        assert_eq!(updated.data["agent_workflow"], task.data["agent_workflow"]);
        assert_eq!(updated.spec["acceptance_criteria"], "原有验收要求");
        assert_eq!(
            updated.revision,
            if label == "修订任务目标" { 2 } else { 1 }
        );
        assert_eq!(
            updated.phase,
            if label == "重新检查同一候选" {
                "check"
            } else {
                "plan"
            }
        );
        assert!(apply(&rt, &task.id, &selected, &input).is_err());
    }
    Ok(())
}

#[test]
fn child_answers_are_bound_to_the_active_local_ancestry() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let (parent, child) = rt.store.write(|db| {
        let parent = db.add_description("整理说明和样例")?;
        let run = db.start(&parent)?;
        let parent = db.split_task(
            &parent,
            &[
                TaskMode::Development.spec_from_text("更新说明")?,
                TaskMode::Development.spec_from_text("更新样例")?,
            ],
            json!({"base":"head", "policy":rt.settings.policy}),
            json!({}),
            &run,
        )?;
        let child = db.get(string(&parent.data, "active_child")?)?;
        let block = decision_block(
            "plan",
            child.revision,
            "选择范围",
            json!({"A":"只改说明"}),
            "task",
        );
        let child = db.patch_task(
            &child,
            "blocked",
            "decision_requested",
            json!({"block":block}),
            block["decision"].clone(),
        )?;
        Ok((parent, child))
    })?;
    let reply = token(&list(&rt, &child.id)?, "只改说明");
    assert!(list(&rt, &parent.id)?.is_empty());
    rt.store
        .write(|db| db.patch_task(&parent, "children", "refresh", json!({}), json!({})))?;
    assert!(apply(&rt, &child.id, &reply, &json!({})).is_err());
    let reply = token(&list(&rt, &child.id)?, "只改说明");
    let updated = apply(&rt, &child.id, &reply, &json!({}))?;
    assert_eq!(updated.data["decision"]["choice"], "A");
    assert_eq!(updated.phase, "plan");
    Ok(())
}

#[test]
fn an_unstarted_brief_can_be_corrected_once_per_token_and_only_on_its_task() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let original = rt.store.write(|db| db.add_topic("第一份简报"))?;
    let other = rt.store.write(|db| db.add_topic("另一份简报"))?;
    let change = token(&list(&rt, &original.id)?, "修订任务目标");
    let input = json!({"text":"修订后的简报"});
    assert!(apply(&rt, &other.id, &change, &input).is_err());
    for bad in [
        json!({"text":" "}),
        json!({"text":"新目标","workflow":"other"}),
        Value::Null,
    ] {
        assert!(apply(&rt, &original.id, &change, &bad).is_err());
    }
    let revised = apply(&rt, &original.id, &change, &input)?;
    assert_eq!(revised.spec["title"], "修订后的简报");
    assert_eq!(revised.revision, original.revision + 1);
    assert_eq!(
        revised.data["agent_workflow"],
        original.data["agent_workflow"]
    );
    assert!(apply(&rt, &original.id, &change, &input).is_err());
    assert_eq!(rt.store.get(&other.id)?, other);
    Ok(())
}

#[test]
fn structured_questions_are_answered_only_through_the_native_window() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| db.add_description("选择存储方式"))?;
    let original = token(&list(&rt, &task.id)?, "修订任务目标");
    let run = rt.store.write(|db| db.start(&task))?;
    assert!(list(&rt, &task.id)?.is_empty());
    assert!(apply(&rt, &task.id, &original, &json!({"text":"无效修订"})).is_err());
    let call = json!({"session_id":"local", "call_id":"question", "args":{"questions":[
        {"header":"存储", "question":"选择数据库", "multiSelect":false, "options":[{"label":"SQLite"},{"label":"MySQL"}]}
    ]}});
    let request = decision::request(&rt, &task, &run, &json!({}), &call)?;
    assert!(list(&rt, &task.id)?.is_empty());
    assert!(
        apply(
            &rt,
            &task.id,
            string(&request, "request_id")?,
            &json!({"text":"新目标"})
        )
        .is_err()
    );
    let waiting = decision::park(&rt, &task, &run)?;
    assert!(list(&rt, &task.id)?.is_empty());
    assert_eq!(decision::pending(&rt, &waiting)?, request);
    decision::answer(
        &rt,
        &waiting,
        string(&request, "request_id")?,
        &json!([{"header":"存储","selected":["SQLite"],"other":null}]),
    )?;
    assert_eq!(rt.store.get(&task.id)?.phase, "plan");
    assert!(list(&rt, &task.id)?.is_empty());
    Ok(())
}

#[test]
fn only_a_fresh_offer_starts_the_selected_workflow_in_the_shared_workspace() -> Result<()> {
    let dir = tempdir()?;
    let repo = dir.path().join("project");
    fs::create_dir(&repo)?;
    init_repo(&repo)?;
    git_text(&repo, &["commit", "--allow-empty", "-qm", "fixture"])?;
    let base = git_text(&repo, &["rev-parse", "HEAD"])?;
    fs::write(repo.join(".loop.toml"), CONFIG)?;
    let rt = Runtime::for_test(&repo)?;
    let source = dir.path().join("notes.json");
    let next = dir.path().join("selected.json");
    let mut definition = json!({"name":"notes", "entry":"author", "hooks":{"after_workflow":[{"handler":"offer_handoff"}]},
        "roles":{"author":{"prompt":"起草","hooks":{"after_agent":[{"handler":"agent:auditor"}]}},"auditor":{"prompt":"独立核对"}}});
    fs::write(&source, definition.to_string())?;
    definition["name"] = json!("selected");
    definition["roles"]["author"]["hooks"]["after_agent"] =
        json!([{"handler":"run_checks"},{"handler":"agent:auditor"}]);
    fs::write(&next, definition.to_string())?;
    let initial = rt.start_workflow(&source, "整理使用说明", false)?;
    let delivered = rt.store.write(|db| {
        let initial = db.patch_task(
            &initial,
            "brainstorm_plan",
            "fixture_base",
            json!({"research_base":base}),
            json!({}),
        )?;
        deliver(db, &initial, &base)
    })?;
    crate::workflow::lifecycle::workflow(&rt, &delivered, "", "after_workflow")?;
    let cards = list(&rt, &initial.id)?;
    assert!(!cards.iter().any(|c| c["input"] == "workflow"));
    let approved = apply(&rt, &initial.id, &token(&cards, "批准并归档"), &json!({}))?;
    let archived = rt.store.write(|db| {
        db.patch_task(
            &approved,
            "done",
            "brainstorm_exported",
            json!({"brainstorm_export":"archive"}),
            json!({}),
        )
    })?;
    assert!(
        !list(&rt, &initial.id)?
            .iter()
            .any(|c| c["input"] == "workflow")
    );
    crate::workflow::lifecycle::workflow(&rt, &archived, "", "after_workflow")?;
    let cards = list(&rt, &initial.id)?;
    let launch = token(&cards, "用成果启动工作流");
    assert!(apply(&rt, &initial.id, &launch, &json!({"text":"缺少指定工作流"})).is_err());
    let input = json!({"workflow":next,"text":"添加样例并运行检查"});
    let target = apply(&rt, &initial.id, &launch, &input)?;
    assert_ne!(target.id, initial.id);
    assert_eq!(target.workflow_definition()?["name"], "selected");
    assert_eq!(target.data["workspace_root_id"], initial.id);
    assert_eq!(target.data["workflow_source"]["task_id"], initial.id);
    assert!(target.parent_id.is_none());
    // Admission has already opened the shared checkout and recorded the new root.
    let refreshed = rt.store.get(&initial.id)?;
    assert_eq!(refreshed.generation, archived.generation);
    assert!(refreshed.data["worktree_retention"]["child_checkpoints"][&target.id].is_object());
    assert_eq!(token(&list(&rt, &initial.id)?, "用成果启动工作流"), launch);
    assert_eq!(apply(&rt, &initial.id, &launch, &input)?.id, target.id);
    assert_eq!(rt.store.get(&initial.id)?, refreshed);
    assert_eq!(rt.store.read(|db| db.all(false))?.len(), 2);
    let blocked = rt.store.write(|db| {
        db.patch_task(
            &target,
            "blocked",
            "fixture_blocked",
            json!({"block":{"reason":"action_limit","resume":"plan"}}),
            json!({}),
        )
    })?;
    let retry = token(&list(&rt, &blocked.id)?, "重试当前步骤");
    assert_eq!(apply(&rt, &blocked.id, &retry, &json!({}))?.phase, "plan");
    rt.store
        .write(|db| db.patch_task(&archived, "done", "stale", json!({}), json!({})))?;
    assert!(apply(&rt, &initial.id, &launch, &input).is_err());
    assert!(list(&rt, &target.id)?.is_empty());
    Ok(())
}

#[test]
fn file_confirmation_rechecks_the_preview_and_only_authorizes_the_shown_digest() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    git_text(&root, &["commit", "--allow-empty", "-qm", "fixture"])?;
    let base = git_text(&root, &["rev-parse", "HEAD"])?;
    let rt = local_runtime(&root, CONFIG)?;
    let task = rt.store.write(|db| {
        let task = db.record_deliverable_intent(
            &db.add_topic("整理说明")?,
            json!({"kind":"staged_apply","paths":["guide.md"]}),
            local_actor()?,
        )?;
        db.patch_task(
            &task,
            "brainstorm_plan",
            "fixture_base",
            json!({"research_base":base}),
            json!({}),
        )
    })?;
    let tree = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    let staging = tree.join(".loopllm/candidate-staging");
    fs::create_dir_all(&staging)?;
    fs::write(staging.join("guide.md"), "# 使用说明\n请先核对回执。\n")?;
    let task = rt.store.write(|db| deliver(db, &task, &base))?;
    let checked = rt
        .store
        .read(|db| brainstorming::preview_apply(db, &task))?;
    assert_eq!(checked["preview"]["ready"], true, "{checked}");
    let cards = list(&rt, &task.id)?;
    let confirm = token(&cards, "应用文件变更");
    let preview = cards.iter().find(|item| item["token"] == confirm).unwrap();
    let digest = string(&task.data["apply_preview"], "digest")?;
    assert_eq!(preview["confirm"], true);
    let detail = string(preview, "detail")?;
    assert!(
        detail.contains(digest)
            && detail.contains("guide.md")
            && detail.contains("+请先核对回执。")
    );
    let path = tree.join("guide.md");
    fs::write(&path, "unexpected")?;
    assert!(apply(&rt, &task.id, &confirm, &json!({})).is_err());
    assert_eq!(fs::read_to_string(&path)?, "unexpected");
    fs::remove_file(&path)?;
    let updated = apply(&rt, &task.id, &confirm, &json!({}))?;
    assert_eq!(updated.data["apply_authorization"]["digest"], digest);
    assert_eq!(
        updated.data["apply_authorization"]["actor"]["user_id"],
        local_actor()?["user_id"]
    );
    assert!(!path.exists());
    assert!(apply(&rt, &task.id, &confirm, &json!({})).is_err());
    Ok(())
}
