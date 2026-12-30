use super::*;
use crate::test_support::{init_repo, write_script};
use std::fs;
use tempfile::TempDir;

const PI: &str = include_str!("../../tests/fixtures/development-tree.py");

fn fixture(limit: usize) -> Result<(TempDir, Runtime, Task)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    let pi = root.join("pi");
    write_script(&pi, PI, 0o755)?;
    fs::write(
        root.join(".loop.toml"),
        format!(
            "[pi]\nbinary={pi:?}\n[project]\nallowed_paths=['*.txt']\n[checks.unit]\nargv=['/bin/sh','-c','test -s alpha.txt']\n[run]\ntask_session_limit={limit}\n"
        ),
    )?;
    fs::write(root.join("original"), "original\n")?;
    git_text(&root, &["add", "original"])?;
    git_text(&root, &["commit", "-qm", "baseline"])?;
    let rt = Runtime::for_test(&root)?;
    let archived=rt.store.write(|db| {
        use crate::brainstorming::{document_digest,local_actor,test_delivery};
        let topic = db.add_fixture(&crate::brainstorming::spec_from_text("Plan the outputs")?,json!({}),TaskMode::Brainstorming)?;
        let manifest=json!({"format":1,"artifact":"topic","base":rt.base()?.unwrap(),"summary":"Draft",
            "paths":["guide.md"],"citations":[],"implementation_acceptance":["Check ordered outputs."]});
        let docs=json!({"guide.md":"Write four outputs in dependency order.","loop-manifest.json":manifest.to_string()});
        let prompt=json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
            "digest":document_digest(&docs)?,"documents":docs,"optional":true});
        let delivered=test_delivery(db,&topic,&prompt)?;
        let approved=db.brainstorm_decide(&delivered,"abcdef123456","approve",None,None,local_actor()?)?;
        db.patch_task(&approved,"done","fixture_archived",json!({"brainstorm_export":null}),json!({}))
    })?;
    // The developer delegates to an implementer, followed by two same-role edges.
    let template = include_str!("../../tests/fixtures/workflows/development.yaml").replacen(
        "  implementer:\n",
        "  implementer:\n    self_call_limit: 2\n",
        1,
    );
    let task =
        rt.fixture_design_handoff_with_template(&archived, "Release all outputs", &template)?;
    Ok((dir, rt, task))
}

fn advance(rt: &Runtime) -> Result<Task> {
    let before = rt.store.read(|db| db.next())?.context("No runnable task")?;
    assert!(rt.tick()?);
    let after = rt.store.get(&before.id)?;
    assert!(
        after.data["action_error"].is_null(),
        "{}",
        after.data["action_error"]
    );
    Ok(after)
}

#[test]
fn nested_implementation_scheduler_resumes_d3_and_integrates_one_tree() -> Result<()> {
    let (_dir, rt, root) = fixture(0)?;
    let base = rt.base()?.unwrap();
    let mut chain = Vec::new();
    for depth in 0..3 {
        let parent = advance(&rt)?;
        assert_eq!(parent.phase, "children", "{}", parent.data);
        let next = rt.store.get(string(&parent.data, "active_child")?)?;
        assert_eq!(next.data["implementation_depth"], depth + 1);
        assert_eq!(next.data["workspace_root_id"], root.id);
        assert_eq!(
            rt.store.task_worktree_directory(&root)?,
            rt.store.task_worktree_directory(&next)?
        );
        chain.push(parent);
    }
    // Workflow references locate inputs. Grant the editable scope separately,
    // before the planner runs, and verify that it cannot expand that scope.
    rt.store.write(|db| {
        for (parent, position, file) in [
            (&chain[2], 0, "alpha.txt"),
            (&chain[2], 1, "beta.txt"),
            (&chain[1], 1, "gamma.txt"),
            (&chain[0], 1, "delta.txt"),
        ] {
            let leaf = db.get(parent.data["children"][position].as_str().unwrap())?;
            assert_eq!(leaf.data["workflow_role"], "implementer");
            assert_eq!(leaf.data["references"], json!([{"path":file}]));
            db.patch_task(
                &leaf,
                &leaf.phase,
                "fixture_scope",
                json!({"implementation_paths":[file]}),
                json!({}),
            )?;
        }
        Ok(())
    })?;
    let started = rt
        .store
        .read(|db| db.development_tree(&db.get(&root.id)?))?;
    assert_eq!(started.len(), 7);
    assert_eq!(started[3]["node"]["depth"], 3);
    assert_eq!(started[3]["node"]["root_task_id"], root.id);
    assert_ne!(
        started[3]["node"]["root_task_id"],
        root.data["approved_design"]["task_id"]
    );
    let leaf = advance(&rt)?;
    assert_eq!(leaf.phase, "implement");
    assert_eq!(leaf.data["allowed"], json!(["alpha.txt"]));
    assert_eq!(advance(&rt)?.phase, "check");
    let rt = Runtime::for_test(&rt.root)?;
    for _ in 0..35 {
        if rt.store.get(&root.id)?.terminal() {
            break;
        }
        let result = advance(&rt)?;
        assert!(
            !matches!(result.phase.as_str(), "blocked" | "publish" | "ci"),
            "{}",
            result.data
        );
    }
    let done = rt.store.get(&root.id)?;
    assert_eq!(done.phase, "done", "{}", done.data);
    let completed = rt.store.read(|db| db.development_tree(&done))?;
    assert_eq!(completed.len(), started.len());
    for (before, after) in started.iter().zip(completed) {
        for key in [
            "node_id",
            "parent_id",
            "depth",
            "root_task_id",
            "task_revision",
        ] {
            assert_eq!(before["node"][key], after["node"][key]);
        }
        assert_eq!(after["node"]["phase"], "done");
    }
    assert_eq!(
        done.data["validation"]["integration"][0]["children"][0]["children"][0]["id"],
        leaf.id
    );
    assert!(rt.store.task_events(&root, "github_intent", 1)?.is_empty());
    for parent in chain {
        let result = rt.store.get(&parent.id)?;
        assert_eq!(result.data["completed_children"], 2);
        assert!(review_matches(&result, &rt.settings.policy));
        let members = result.data["validation"]["integration"].as_array().unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[1]["base"], members[0]["head"]);
        assert_eq!(members[1]["head"], result.data["candidate"]);
    }
    let tree = rt.store.task_worktree_directory(&done)?;
    assert_eq!(
        git_text(&tree, &["rev-parse", "HEAD"])?,
        done.data["candidate"]
    );
    assert_eq!(
        git_text(&tree, &["rev-list", "--count", &format!("{base}..HEAD")])?,
        "4"
    );
    assert_eq!(
        git_text(&rt.root, &["worktree", "list", "--porcelain"])?
            .matches("worktree ")
            .count(),
        2
    );
    for name in ["alpha", "beta", "gamma", "delta"] {
        assert_eq!(
            fs::read_to_string(tree.join(format!("{name}.txt")))?,
            format!("Write {name}\n")
        );
        assert!(!rt.root.join(format!("{name}.txt")).exists());
    }
    rt.store.write(|db| {
        db.event("development_review_call",json!({"tool":"record_finding","session":"late","receipt_id":"late","body":{"severity":"blocking","summary":"Late leaf failure"}}),Some(&leaf),None)?;
        assert!(review::validate_snapshot(db,&done,&done.data["review"]).is_err());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn source_handoff_persisted_grandchild_stops_after_an_amendment() -> Result<()> {
    let (_dir, rt, root) = fixture(0)?;
    let source = rt
        .store
        .get(string(&root.data["approved_design"], "task_id")?)?;
    let parent = advance(&rt)?;
    let child = advance(&rt)?;
    let leaf = advance(&rt)?;
    assert_eq!(parent.id, root.id);
    assert_eq!(child.parent_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(leaf.parent_id.as_deref(), Some(child.id.as_str()));
    assert!(child.data["approved_design"].is_null() && leaf.data["approved_design"].is_null());
    assert_eq!(leaf.phase, "children");
    let grandchild = rt.store.get(string(&leaf.data, "active_child")?)?;
    assert_eq!(grandchild.parent_id.as_deref(), Some(leaf.id.as_str()));
    assert_eq!(advance(&rt)?.phase, "implement");
    rt.store.write(|db| {
        db.event(
            "research_report_amendment",
            json!({"message":"Withdraw the old rule"}),
            Some(&source),
            None,
        )
    })?;
    let rt = Runtime::for_test(&rt.root)?;
    let blocked = advance(&rt)?;
    assert_eq!(blocked.id, grandchild.id);
    assert_eq!(blocked.data["block"]["reason"], "design_evidence_changed");
    assert_eq!(
        rt.store.task_events(&grandchild, "pi_session", 10)?.len(),
        1
    );
    assert!(
        !rt.store
            .task_worktree_directory(&root)?
            .join("alpha.txt")
            .exists()
    );
    assert!(
        rt.store
            .task_events(&root, "candidate_approved", 1)?
            .is_empty()
    );
    assert!(rt.store.read(|db| db.next())?.is_none());
    Ok(())
}

#[test]
fn nested_implementation_budget_and_cancellation_reach_descendants() -> Result<()> {
    let (_dir, rt, root) = fixture(3)?;
    for _ in 0..3 {
        assert_eq!(advance(&rt)?.phase, "children");
    }
    let leaf = advance(&rt)?;
    assert_eq!(leaf.data["block"]["reason"], "task_budget");
    assert_eq!(leaf.data["implementation_depth"], 3);
    assert!(rt.store.task_events(&leaf, "pi_session", 1)?.is_empty());
    let root = rt.store.get(&root.id)?;
    let revised = patch(&root.spec, json!({"objective":"New scope"}));
    let updated = rt.store.write(|db| db.revise(&root, &revised, None))?;
    assert_eq!(rt.store.read(|db| db.development_tree(&updated))?.len(), 1);
    for child in rt
        .store
        .read(|db| db.all(false))?
        .into_iter()
        .filter(|task| task.parent_id.is_some())
    {
        assert_eq!(child.phase, "cancelled");
    }
    assert_eq!(rt.store.get(&leaf.id)?.phase, "cancelled");
    assert!(rt.store.task_worktree_directory(&root)?.is_dir());
    Ok(())
}
