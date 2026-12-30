use super::*;
use crate::brainstorming::{document_digest, test_delivery};
use crate::test_support::init_repo;
use crate::workspace::git_text;
use std::{fs, path::PathBuf};
use tempfile::{TempDir, tempdir};

impl Runtime {
    pub(crate) fn fixture_design_handoff(&self, source: &Task, brief: &str) -> Result<Task> {
        self.fixture_design_handoff_with_template(
            source,
            brief,
            include_str!("../../../tests/fixtures/workflows/development.yaml"),
        )
    }

    pub(crate) fn fixture_design_handoff_with_template(
        &self,
        source: &Task,
        brief: &str,
        template: &str,
    ) -> Result<Task> {
        let path = self.root.join("fixture-target.yaml");
        fs::write(&path, template)?;
        lifecycle::workflow(self, source, "", "after_workflow")?;
        start(self, source, &path, brief)
    }
}

fn project_fixture() -> Result<(TempDir, Runtime)> {
    let dir = tempdir()?;
    init_repo(dir.path())?;
    fs::write(
        dir.path().join(".loop.toml"),
        "[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n",
    )?;
    let rt = Runtime::for_test(dir.path())?;
    Ok((dir, rt))
}

fn workflow_file(rt: &Runtime, name: &str, code: bool, offer: bool) -> Result<PathBuf> {
    let mut steps = vec![];
    if code {
        steps.push(json!({"handler":"run_checks"}));
    }
    steps.push(json!({"handler":"agent:reader"}));
    let mut definition = json!({"name":name,"entry":"writer","roles":{
        "writer":{"prompt":"Write the artifact.","hooks":{"after_agent":steps}},
        "reader":{"prompt":"Review the artifact."}
    }});
    if offer {
        definition["hooks"] = json!({"after_workflow":[{"handler":"offer_handoff"}]});
    }
    let path = rt.root.join(format!("{name}.json"));
    fs::write(&path, definition.to_string())?;
    Ok(path)
}

fn deliver(rt: &Runtime, root: &Task) -> Result<Task> {
    let manifest = json!({"format":1,"base":"a".repeat(40),"summary":"Storage",
        "paths":["notes.md"],"citations":[]});
    let docs =
        json!({"notes.md":"Keep a local database.","loop-manifest.json":manifest.to_string()});
    let prompt = json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
        "documents":docs,"digest":document_digest(&docs)?,"optional":true});
    rt.store.write(|db| test_delivery(db, root, &prompt))
}

fn archive(rt: &Runtime, delivered: &Task) -> Result<Task> {
    rt.store.write(|db| {
        let approved = db.brainstorm_decide(
            delivered,
            "abcdef123456",
            "approve",
            None,
            None,
            local_actor()?,
        )?;
        db.patch_task(
            &approved,
            "done",
            "brainstorm_exported",
            json!({"brainstorm_export":"archive"}),
            json!({}),
        )
    })
}

#[test]
fn only_current_human_approved_delivery_with_a_successful_hook_can_continue() -> Result<()> {
    let (_dir, rt) = project_fixture()?;
    let tree = git_text(&rt.root, &["write-tree"])?;
    let base = git_text(&rt.root, &["commit-tree", &tree, "-m", "baseline"])?;
    git_text(&rt.root, &["update-ref", "HEAD", &base])?;
    let next = workflow_file(&rt, "custom-notes", false, true)?;
    let code = workflow_file(&rt, "custom-checks", true, true)?;
    let brief = "Document the migration path.";
    for offer in [false, true] {
        let path = workflow_file(&rt, "custom-source", false, offer)?;
        let root = rt.start_workflow(&path, "Store a note.", false)?;
        let delivered = deliver(&rt, &root)?;
        lifecycle::workflow(&rt, &delivered, "", "after_workflow")?;
        assert!(!rt.store.read(|db| available(&rt, db, &delivered))?);
        assert!(start(&rt, &delivered, &next, brief).is_err());
        let source = archive(&rt, &delivered)?;
        assert!(start(&rt, &source, &next, brief).is_err());
        lifecycle::workflow(&rt, &source, "", "after_workflow")?;
        rt.store.read(|db| {
            let before = db.total_changes();
            assert_eq!(available(&rt, db, &source)?, offer);
            assert_eq!(db.total_changes(), before);
            Ok(())
        })?;
        if !offer {
            assert!(start(&rt, &source, &next, brief).is_err());
            continue;
        }
        assert!(start(&rt, &source, &next, "  ").is_err());
        let target = start(&rt, &source, &next, brief)?;
        assert_eq!(target.workflow_definition()?["name"], "custom-notes");
        assert_eq!(target.spec["objective"], brief);
        assert_eq!(target.data["workflow_source"]["task_id"], source.id);
        assert_eq!(
            target.data["approved_design"]["documents"],
            source.data["brainstorm_documents"]
        );
        assert!(target.data["workspace_root_id"].is_null());
        assert!(target.data["require_publication"].is_null());
        let copy = rt.root.join("another-export.json");
        fs::copy(&next, &copy)?;
        assert_eq!(start(&rt, &source, &copy, brief)?.id, target.id);
        assert_eq!(
            rt.store
                .task_events(&target, "workflow_continued", 5)?
                .len(),
            1
        );
        let mut different = target.workflow_definition()?.clone();
        different["roles"]["writer"]["prompt"] = json!("A changed prompt");
        fs::write(&copy, different.to_string())?;
        assert!(start(&rt, &source, &copy, brief).is_err());
        assert!(
            rt.store
                .read(|db| db.brainstorm_implementations(&source))?
                .is_empty()
        );
        let offer = crate::workflow::actions::list(&rt, &source.id)?
            .into_iter()
            .find(|card| card["input"] == "workflow")
            .context("Missing workflow action.")?;
        let launch = || {
            crate::workflow::actions::apply(
                &rt,
                &source.id,
                string(&offer, "token")?,
                &json!({"workflow":code, "text":"Preserve existing local notes."}),
            )
        };
        let checked = launch()?;
        assert_eq!(checked.data["workspace_root_id"], source.id);
        let refreshed = rt.store.get(&source.id)?;
        assert_eq!(refreshed.generation, source.generation);
        assert_eq!(
            refreshed.data["brainstorm_digest"],
            source.data["brainstorm_digest"]
        );
        assert!(refreshed.data["worktree_retention"]["child_checkpoints"][&checked.id].is_object());
        assert_eq!(launch()?.id, checked.id);
        assert_eq!(checked.workflow_definition()?["name"], "custom-checks");
        assert_eq!(
            checked.data["acceptance_items"][0]["text"],
            "Preserve existing local notes."
        );
        let current = archive(&rt, &deliver(&rt, &target)?)?;
        lifecycle::workflow(&rt, &current, "", "after_workflow")?;
        let later = start(&rt, &current, &next, "Document imports.")?;
        rt.store.read(|db| require_source(db, &later))?;
        rt.store.write(|db| {
            db.execute(
                "DELETE FROM events WHERE task_id=? AND kind='workflow_hook'",
                [&source.id],
            )?;
            assert!(require_source(db, &later).is_err());
            assert!(require_source(db, &checked).is_err());
            Ok(())
        })?;
        assert!(!rt.store.read(|db| available(&rt, db, &current))?);
    }
    Ok(())
}

fn approved_code(rt: &Runtime, root: &Task) -> Result<Task> {
    let tree = git_text(&rt.root, &["write-tree"])?;
    let base = git_text(&rt.root, &["commit-tree", &tree, "-m", "baseline"])?;
    let head = git_text(
        &rt.root,
        &["commit-tree", &tree, "-p", &base, "-m", "reviewed"],
    )?;
    let source = rt.store.write(|db| {
        let binding = json!({"base":base,"head":head,"policy":rt.settings.policy,"revision":root.revision});
        let checked = db.patch_task(root,"review","checks_passed",json!({
            "base":base,"candidate":head,"policy":rt.settings.policy,
            "validation":crate::patch(&binding,json!({"checks":{"test":{"exit":0,"assertions":{}}}})),
            "review":crate::patch(&binding,json!({"verdict":"approve"}))
        }), json!({}))?;
        let approved = crate::engine::review::test_bound_approval(db,&checked)?;
        db.test_transition(&approved,"done","accepted",Value::Null,json!({}))
    })?;
    lifecycle::workflow(rt, &source, "", "after_workflow")?;
    Ok(source)
}

#[test]
fn code_commit_can_feed_either_capability_and_requires_its_review_throughout() -> Result<()> {
    let (_dir, rt) = project_fixture()?;
    let code = workflow_file(&rt, "check-note", true, true)?;
    let notes = workflow_file(&rt, "write-note", false, true)?;
    let root = rt.start_workflow(&code, "Store a note.", false)?;
    let source = approved_code(&rt, &root)?;
    assert!(rt.store.read(|db| available(&rt, db, &source))?);
    let followup = start(&rt, &source, &code, "Update a note.")?;
    let summary = start(&rt, &source, &notes, "Summarize the patch.")?;
    for task in [&summary, &followup] {
        assert_eq!(
            task.data["workflow_source"]["candidate"],
            source.data["candidate"]
        );
        assert_eq!(task.data["workflow_source"]["base"], source.data["base"]);
        assert!(task.data["workspace_root_id"].is_null());
        rt.store.read(|db| require_source(db, task))?;
        let mut broken = task.clone();
        broken
            .data
            .as_object_mut()
            .unwrap()
            .remove("workflow_source");
        assert!(rt.store.read(|db| require_source(db, &broken)).is_err());
    }
    rt.store.write(|db| {
        let revised = db.revise(
            &summary,
            &summary
                .mode
                .spec_from_text("Summarize the approved change.")?,
            None,
        )?;
        assert_eq!(
            revised.data["workflow_source"],
            summary.data["workflow_source"]
        );
        require_source(db, &revised)?;
        for (field, changed) in [
            ("brainstorm_owner", json!(-1)),
            ("workflow_source_thread", json!(crate::id())),
            ("review_input", json!({"task_id":source.id})),
            ("require_publication", json!(true)),
            ("workspace_root_id", json!(source.id)),
        ] {
            let mut altered = revised.clone();
            altered.data[field] = changed;
            assert!(require_source(db, &altered).is_err(), "{field}");
        }
        Ok(())
    })?;
    assert!(start(&rt, &source, &notes, "Summarize the patch.").is_err());
    let second = approved_code(&rt, &followup)?;
    let later = start(&rt, &second, &notes, "Record both steps.")?;
    rt.store.read(|db| require_source(db, &later))?;
    rt.store.write(|db| {
        let mut cycle = later.clone();
        cycle.data["workflow_source"]["task_id"] = json!(cycle.id);
        db.execute(
            "UPDATE tasks SET data=? WHERE id=?",
            rusqlite::params![cycle.data, cycle.id],
        )?;
        assert!(require_source(db, &later).is_err());
        db.execute(
            "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_continued'",
            rusqlite::params![receipt(&cycle), cycle.id],
        )?;
        assert!(require_source(db, &cycle).is_err());
        db.execute(
            "UPDATE tasks SET data=? WHERE id=?",
            rusqlite::params![later.data, later.id],
        )?;
        db.execute(
            "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_continued'",
            rusqlite::params![receipt(&later), later.id],
        )?;
        require_source(db, &later)?;
        db.execute(
            "DELETE FROM events WHERE task_id=? AND kind='candidate_approved'",
            [&source.id],
        )?;
        assert!(require_source(db, &summary).is_err());
        assert!(require_source(db, &later).is_err());
        Ok(())
    })?;
    assert!(start(&rt, &source, &code, "Update a note.").is_err());
    Ok(())
}
