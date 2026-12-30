use super::*;
use crate::{
    id, string,
    test_support::init_repo,
    workspace::{git_bytes, git_text},
};
use std::{fs, os::unix::fs::symlink, path::PathBuf};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    rt: Runtime,
    workflow: PathBuf,
    base: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let repo = dir.join("project");
        fs::create_dir(&repo)?;
        init_repo(&repo)?;
        fs::write(repo.join("tracked"), "original\n")?;
        fs::write(repo.join("unrelated"), "clean\n")?;
        fs::write(repo.join(".gitignore"), "ignored\n")?;
        git_bytes(&repo, &["add", "tracked", "unrelated", ".gitignore"])?;
        git_bytes(&repo, &["commit", "-qm", "initial"])?;
        let base = git_text(&repo, &["rev-parse", "HEAD"])?;
        fs::write(
            repo.join(".loop.toml"),
            "[project]\nallowed_paths=['**']\n[checks.test]\nargv=['true']\n",
        )?;
        let workflow = dir.join("repair.yaml");
        let template = include_str!("../../../tests/fixtures/workflows/development.yaml");
        fs::write(
            &workflow,
            template.replace("name: development", "name: fix_one_change"),
        )?;
        let rt = Runtime::open_in(&repo, dir.join("state"))?;
        Ok(Self {
            _temp: temp,
            rt,
            workflow,
            base,
        })
    }

    fn selected(&self, path: &str, source: Option<(&Task, &str)>) -> Result<Value> {
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--ignore-submodules=dirty",
            "--submodule=short",
            "--no-relative",
            &self.base,
        ];
        args.extend(source.map(|(_, head)| head));
        args.extend(["--patch", "--", path]);
        let diff = String::from_utf8(git_bytes(&self.rt.root, &args)?)?;
        Ok(
            json!({"path":path,"base":self.base,"task_id":source.map(|(task,_)| &task.id),"diff":diff}),
        )
    }

    fn start(&self, selection: &Value) -> Result<Task> {
        start(
            &self.rt,
            &self.workflow,
            "Repair the selected change",
            selection,
            false,
        )
    }

    fn implement(&self, task: &Task, path: &str) -> Result<Task> {
        self.rt.store.write(|db| {
            db.patch_task(
                task,
                "implement",
                "plan_frozen",
                json!({"allowed":[path],"base":self.base,"checkpoint":self.base}),
                json!({}),
            )
        })
    }
}

#[test]
fn only_selected_file_is_frozen_and_applied_once_under_the_plan() -> Result<()> {
    let f = Fixture::new()?;
    let rt = &f.rt;
    let name = "tracked";
    fs::write(rt.root.join(name), "selected\n")?;
    git_bytes(&rt.root, &["add", name])?;
    fs::write(rt.root.join("unrelated"), "private edit\n")?;
    fs::write(rt.root.join("other"), "untracked\n")?;
    let index = fs::read(rt.root.join(".git/index"))?;
    let selection = f.selected(name, None)?;
    let task = f.start(&selection)?;
    assert_eq!(task.id, f.start(&selection)?.id);
    assert!(
        task.spec["constraints"]
            .as_str()
            .unwrap()
            .contains("read_input")
    );
    assert!(!task.data.to_string().contains("+selected"));
    let inputs = rt.workspace_inputs(&task)?;
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0]["path"], name);
    assert_eq!(inputs[1]["path"], "tracked.diff");
    assert_eq!(
        fs::read_to_string(string(&inputs[0], "file")?)?,
        "selected\n"
    );
    assert_eq!(
        fs::read_to_string(string(&inputs[1], "file")?)?,
        selection["diff"]
    );
    fs::write(rt.root.join(name), "new local edit\n")?;
    assert!(
        f.start(&selection)
            .unwrap_err()
            .to_string()
            .contains("Refresh")
    );
    let edited = f.selected(name, None)?;
    assert_ne!(task.id, f.start(&edited)?.id);
    let task = f.implement(&task, name)?;
    let tree = rt.task_worktree(&task, &f.base)?;
    let tree = tree.as_ref();
    assert_eq!(fs::read_to_string(tree.join(name))?, "original\n");
    assert_eq!(fs::read_to_string(tree.join("unrelated"))?, "clean\n");
    assert!(!tree.join("other").exists());
    assert!(
        rt.apply_review_input(&task, tree, &["unrelated".into()])
            .is_err()
    );
    let apply = || rt.apply_review_input(&task, tree, &[name.into()]);
    fs::write(tree.join(name), "preserve me")?;
    assert!(apply().is_err());
    assert_eq!(fs::read_to_string(tree.join(name))?, "preserve me");
    fs::write(tree.join(name), "original\n")?;
    apply()?;
    assert_eq!(fs::read_to_string(tree.join(name))?, "selected\n");
    fs::write(tree.join(name), "author revision\n")?;
    apply()?;
    assert_eq!(fs::read_to_string(tree.join(name))?, "author revision\n");
    assert_eq!(git_text(tree, &["rev-parse", "HEAD"])?, f.base);
    assert_eq!(fs::read(rt.root.join(".git/index"))?, index);
    assert_eq!(fs::read_to_string(rt.root.join(name))?, "new local edit\n");
    assert_eq!(
        rt.store
            .read(|db| db.events(Some(&task.id), 10, None, Some("review_input_applied")))?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn untracked_and_deleted_changes_can_be_checkpointed_without_the_main_checkout() -> Result<()> {
    let f = Fixture::new()?;
    let rt = &f.rt;
    git_bytes(&rt.root, &["config", "core.whitespace", "cr-at-eol"])?;
    fs::create_dir(rt.root.join("new"))?;
    let name = "new/item.txt";
    fs::write(rt.root.join(name), "hello\r\nworld")?;
    let addition = json!({"path":name,"task_id":null,"base":f.base,
        "diff":"--- /dev/null\n+++ b/new/item.txt\n@@ -0,0 +1,2 @@\n+hello\r\n+world\n\\ No newline at end of file\n"});
    let added = f.start(&addition)?;
    fs::remove_file(rt.root.join(name))?;
    fs::remove_file(rt.root.join("tracked"))?;
    let deleted = f.start(&f.selected("tracked", None)?)?;
    fs::write(rt.root.join("tracked"), "back in main checkout\n")?;
    for (task, path) in [(added, name), (deleted, "tracked")] {
        let task = f.implement(&task, path)?;
        let tree = rt.task_worktree(&task, &f.base)?;
        let editable = task.implementation_paths()?;
        rt.apply_review_input(&task, tree.as_ref(), &editable)?;
        if path == name {
            assert_eq!(
                fs::read_to_string(tree.as_ref().join(name))?,
                "hello\r\nworld"
            );
        } else {
            assert!(!tree.as_ref().join(path).exists());
            assert_eq!(rt.workspace_inputs(&task)?[0]["path"], "tracked.diff");
        }
        let head = rt
            .save_checkpoint(tree.as_ref(), &f.base, &editable, &id(), Some(&task))?
            .context("Missing checkpoint.")?;
        assert_eq!(
            rt.checkpoint_paths(&f.base, &head)?
                .into_iter()
                .collect::<Vec<_>>(),
            editable
        );
    }
    assert_eq!(
        fs::read_to_string(rt.root.join("tracked"))?,
        "back in main checkout\n"
    );
    Ok(())
}

#[test]
fn review_binding_checks_root_ownership_and_uses_a_childs_own_baseline() -> Result<()> {
    let f = Fixture::new()?;
    let root =
        f.rt.start_workflow(&f.workflow, "Choose a baseline", false)?;
    assert_eq!(
        review_binding(&root)?,
        (
            format!("refs/heads/{}", root.branch),
            format!("refs/pi-loop/task-heads/{}", root.id),
            f.base.clone(),
        )
    );
    for field in ["root_task_id", "branch"] {
        let mut other = root.clone();
        other.data["worktree_retention"][field] = json!("another");
        assert!(review_binding(&other).is_err());
    }
    let mut child = root.clone();
    child.parent_id = Some(root.id.clone());
    child.id = id();
    child.branch = "repair/child".into();
    child.data["base"] = Value::Null;
    assert!(review_binding(&child).is_err());
    let assigned = "1".repeat(40);
    child.data["assigned_base"] = json!(assigned);
    assert_eq!(
        review_binding(&child)?,
        (
            "refs/heads/repair/child".into(),
            format!("refs/pi-loop/task-heads/{}", child.id),
            assigned,
        )
    );
    child.data["base"] = json!("--stat");
    assert!(review_binding(&child).is_err());
    child.data["base"] = json!(f.base);
    assert_eq!(review_binding(&child)?.2, f.base);
    child.branch = "../invalid".into();
    assert!(review_binding(&child).is_err());
    let mut chat = root;
    chat.source = "chat".into();
    assert!(review_binding(&chat).is_err());
    Ok(())
}

#[test]
fn task_input_uses_the_owned_commit_and_rechecks_the_owner_and_saved_base() -> Result<()> {
    let f = Fixture::new()?;
    let rt = &f.rt;
    let source = rt.start_workflow(&f.workflow, "Previous work", false)?;
    let head = {
        let tree = rt.task_worktree(&source, &f.base)?;
        fs::write(tree.as_ref().join("tracked"), "from checkpoint\n")?;
        let head = rt
            .save_checkpoint(
                tree.as_ref(),
                &f.base,
                &["tracked".into()],
                &id(),
                Some(&source),
            )?
            .unwrap();
        fs::write(tree.as_ref().join("tracked"), "not yet submitted\n")?;
        head
    };
    fs::write(rt.root.join("tracked"), "main edit\n")?;
    let selected = f.selected("tracked", Some((&source, &head)))?;
    let repair = f.start(&selected)?;
    assert_eq!(repair.data["review_input"]["head"], head);
    let inputs = rt.workspace_inputs(&repair)?;
    assert_eq!(
        fs::read_to_string(string(&inputs[0], "file")?)?,
        "from checkpoint\n"
    );
    let bad = crate::patch(&selected, json!({"base":head}));
    assert!(f.start(&bad).is_err());
    git_bytes(
        &rt.root,
        &[
            "update-ref",
            &format!("refs/pi-loop/task-heads/{}", source.id),
            &f.base,
        ],
    )?;
    assert!(f.start(&selected).is_err());
    Ok(())
}

#[test]
fn interrupted_install_requires_the_exact_postimage_and_never_replays() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new()?;
    let rt = &f.rt;
    fs::write(rt.root.join("tracked"), "reviewed\n")?;
    let task = f.implement(&f.start(&f.selected("tracked", None)?)?, "tracked")?;
    let tree = rt.task_worktree(&task, &f.base)?;
    let target = tree.as_ref().join("tracked");
    let apply = || rt.apply_review_input(&task, tree.as_ref(), &["tracked".into()]);
    // A failure writing the receipt rolls back the transaction after the filesystem write.
    rt.store.write(|db| {
        db.execute("CREATE TRIGGER interrupt BEFORE INSERT ON events WHEN NEW.kind='review_input_applied' BEGIN SELECT RAISE(ABORT,'interrupted'); END", [])?;
        Ok(())
    })?;
    assert!(apply().is_err());
    assert_eq!(fs::read_to_string(&target)?, "reviewed\n");
    rt.store.write(|db| {
        db.execute("DROP TRIGGER interrupt", [])?;
        Ok(())
    })?;
    fs::write(&target, "unsaved edits\n")?;
    assert!(apply().is_err());
    assert_eq!(fs::read_to_string(&target)?, "unsaved edits\n");
    fs::write(&target, "reviewed\n")?;
    let inode = target.metadata()?.ino();
    apply()?;
    assert_eq!(target.metadata()?.ino(), inode);
    let events = rt
        .store
        .read(|db| db.events(Some(&task.id), 10, None, Some("review_input_applied")))?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data"]["recovered"], true);
    // The same checkpoint without the applied bytes must not report a restored change.
    fs::write(&target, "original\n")?;
    assert!(apply().is_err());
    assert_eq!(fs::read_to_string(&target)?, "original\n");
    fs::write(&target, "author edit\n")?;
    apply()?;
    assert_eq!(fs::read_to_string(&target)?, "author edit\n");
    Ok(())
}

#[test]
fn stage_filters_cannot_turn_an_empty_scope_into_a_write_grant() -> Result<()> {
    let f = Fixture::new()?;
    let rt = &f.rt;
    fs::write(rt.root.join("tracked"), "selected\n")?;
    let task = f.implement(&f.start(&f.selected("tracked", None)?)?, "unrelated")?;
    let tree = rt.task_worktree(&task, &f.base)?;
    let path = tree.as_ref().join("tracked");
    let phase = |task: &Task, fields| {
        rt.store
            .write(|db| db.patch_task(task, "implement", "step", fields, json!({})))
    };
    let apply =
        |task: &Task| rt.apply_review_input(task, tree.as_ref(), &task.implementation_paths()?);
    assert!(apply(&task).is_err());
    let tests = phase(
        &task,
        json!({"regression":{"test_first":true,"test_paths":["unrelated"]}}),
    )?;
    apply(&tests)?;
    let ready = phase(&tests, json!({"regression_tests_ready":true}))?;
    assert!(ready.implementation_paths()?.is_empty());
    apply(&ready)?;
    let red = phase(&ready, json!({"regression_red":{"result":"failed"}}))?;
    assert!(red.implementation_paths()?.is_empty());
    assert!(apply(&red).is_err());
    assert_eq!(fs::read_to_string(&path)?, "original\n");
    // An intentionally omitted local list can edit non-test files after reproduction.
    let open = phase(&red, json!({"allowed":[]}))?;
    let mut stale = open.clone();
    stale.data["review_input"]["sha256"] = Value::Null;
    assert!(apply(&stale).is_err());
    let mut stale = open.clone();
    stale.source = "scout".into();
    assert!(apply(&stale).is_err());
    assert_eq!(fs::read_to_string(&path)?, "original\n");
    apply(&open)?;
    assert_eq!(fs::read_to_string(&path)?, "selected\n");
    Ok(())
}

#[test]
fn invalid_sources_and_forged_or_stale_selections_do_not_queue_tasks() -> Result<()> {
    let f = Fixture::new()?;
    let rt = &f.rt;
    fs::write(rt.root.join("tracked"), "current\n")?;
    let selection = f.selected("tracked", None)?;
    for fields in [
        json!({"path":"../escape"}),
        json!({"path":".git/config"}),
        json!({"path":"/tmp/file"}),
        json!({"task_id":42}),
        json!({"base":"HEAD"}),
        json!({"task_id":id()}),
        json!({"diff":"forged"}),
        json!({"authorized_inputs":["unrelated"]}),
        json!({"diff":"x".repeat(LIMIT + 1)}),
    ] {
        assert!(f.start(&crate::patch(&selection, fields)).is_err());
    }
    assert!(start(rt, &f.workflow, "Fix it", &selection, true).is_err());
    for name in [
        ".env.local",
        "secret.key",
        "ignored",
        "linked",
        "hardlinked",
        "outside/item",
    ] {
        match name {
            "linked" => symlink("tracked", rt.root.join(name))?,
            "hardlinked" => fs::hard_link(rt.root.join("tracked"), rt.root.join(name))?,
            "outside/item" => symlink("..", rt.root.join("outside"))?,
            _ => fs::write(rt.root.join(name), "current\n")?,
        }
        let candidate = json!({"path":name,"base":f.base,"task_id":null,
            "diff":format!("--- /dev/null\n+++ b/{name}\n@@ -0,0 +1,1 @@\n+current\n")});
        assert!(f.start(&candidate).is_err(), "{name}");
    }
    fs::remove_file(rt.root.join("hardlinked"))?;
    git_bytes(&rt.root, &["rm", "--cached", "-q", "tracked"])?;
    // A deleted index entry with a new untracked copy must not freeze the unreviewed bytes.
    assert!(f.start(&f.selected("tracked", None)?).is_err());
    git_bytes(&rt.root, &["add", "tracked"])?;
    for text in [
        "contains\0binary".to_owned(),
        "-----BEGIN PRIVATE KEY-----".to_owned(),
        format!("SERVICE_API_KEY={}", "a".repeat(32)),
        "x".repeat(LIMIT + 1),
    ] {
        fs::write(rt.root.join("tracked"), text)?;
        assert!(f.start(&f.selected("tracked", None)?).is_err());
    }
    fs::write(
        &f.workflow,
        include_str!("../../../tests/fixtures/workflows/brainstorming.yaml"),
    )?;
    assert!(
        f.start(&selection)
            .unwrap_err()
            .to_string()
            .contains("run_checks")
    );
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}
