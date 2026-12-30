//! Exercise the public runtime with one library file outside both Git roots.
mod support;

use std::{fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use orbita::{Runtime, string, workflow::decision};
use serde_json::json;

const TEMPLATE: &str = include_str!("fixtures/workflows/development.yaml");
const ENABLED: &str = "[project]\nallowed_paths=['src/**']\n[checks.local]\nargv=['/usr/bin/true']\n[pi]\nbinary='/usr/bin/false'\n";
const RESTRICTED: &str = "[project]\nbrainstorming_only=true\n[pi]\nbinary='/usr/bin/false'\n";

fn project(root: &Path, policy: &str) -> Result<Runtime> {
    fs::create_dir(root)?;
    let status = Command::new("git")
        .current_dir(root)
        .args(["init", "-q", "--template="])
        .status()?;
    ensure!(status.success(), "git init failed in {root:?}");
    fs::write(root.join(".loop.toml"), policy)?;
    Runtime::open(root)
}

fn isolated(test: impl FnOnce(&Path, &Path, &Path) -> Result<()>) -> Result<()> {
    support::isolated("", "/usr/bin:/bin", |home| {
        let file = home.join("library.yaml");
        fs::write(&file, TEMPLATE)?;
        test(&home.join("alpha"), &home.join("beta"), &file)
    })
}

#[test]
fn global_template_edits_only_affect_future_topics() -> Result<()> {
    isolated(|alpha, beta, file| {
        let a = project(alpha, ENABLED)?;
        let b = project(beta, ENABLED)?;
        let before = a.preflight_workflow(file, false)?;
        assert_eq!(b.preflight_workflow(file, false)?, before);
        for rt in [&a, &b] {
            assert!(rt.store.read(|db| db.all(false))?.is_empty());
        }
        let first = a.start_workflow(file, "Alpha private request", false)?;
        fs::write(
            file,
            TEMPLATE.replacen("name: development", "name: revised", 1),
        )?;
        let after = b.preflight_workflow(file, false)?;
        assert_ne!(before["digest"], after["digest"]);
        let second = b.start_workflow(file, "Beta private request", false)?;
        assert_ne!(first.id, second.id);
        drop((a, b));
        fs::remove_file(file)?;
        for (root, own, foreign, snapshot, forbidden) in [
            (alpha, &first, &second, before, "Beta private request"),
            (beta, &second, &first, after, "Alpha private request"),
        ] {
            let rt = Runtime::open(root)?;
            let history = rt.store.read(|db| db.all(false))?;
            assert_eq!(history.as_slice(), std::slice::from_ref(own));
            assert_eq!(history[0].data["agent_workflow"], snapshot);
            assert!(history[0].data.get("workflow_source_thread").is_none());
            assert!(!history[0].data.to_string().contains(forbidden));
            assert!(rt.store.get(&foreign.id).is_err());
            assert!(rt.stop_workflow(&foreign.id, foreign.revision).is_err());
        }
        Ok(())
    })
}

#[test]
fn confirmation_retries_are_scoped_to_one_project_and_one_topic() -> Result<()> {
    isolated(|alpha, beta, file| {
        let a = project(alpha, ENABLED)?;
        let b = project(beta, ENABLED)?;
        let launch =
            |rt: &Runtime, key: &str| rt.start_workflow_request(file, "Same request", false, key);
        let first = launch(&a, "confirm-1")?;
        let peer = launch(&b, "confirm-1")?;
        assert_ne!(first.id, peer.id);
        assert_eq!(launch(&a, "confirm-1")?.id, first.id);
        let next = launch(&a, "confirm-2")?;
        assert_ne!(next.id, first.id);
        fs::write(
            file,
            TEMPLATE.replacen("name: development", "name: revised", 1),
        )?;
        assert!(
            launch(&a, "confirm-1").is_err(),
            "a retry must not silently accept changed template content"
        );
        assert_eq!(a.store.read(|db| db.all(false))?.len(), 2);
        assert_eq!(b.store.read(|db| db.all(false))?, [peer]);
        a.store.write(|db| db.start(&first))?;
        assert!(a.store.write(|db| db.start(&first)).is_err());
        let survivor = a.store.write(|db| db.start(&next))?;
        assert_eq!(a.stop_workflow(&first.id, first.revision)?["runs"], 1);
        let active = a.store.read(|db| db.active_runs())?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["id"], survivor);
        Ok(())
    })
}

#[test]
fn admission_rechecks_target_permissions_after_preview() -> Result<()> {
    isolated(|alpha, beta, file| {
        let a = project(alpha, ENABLED)?;
        let b = project(beta, ENABLED)?;
        b.preflight_workflow(file, false)?;
        fs::write(beta.join(".loop.toml"), RESTRICTED)?;
        a.start_workflow(file, "Implement feature", false)?;
        for target in [b, Runtime::open(beta)?] {
            assert!(target.preflight_workflow(file, false).is_err());
            assert!(
                target
                    .start_workflow(file, "Implement feature", false)
                    .is_err()
            );
            assert!(target.store.read(|db| db.all(false))?.is_empty());
        }
        Ok(())
    })
}

#[test]
fn stopping_one_run_rejects_late_replies_without_interrupting_its_peer() -> Result<()> {
    isolated(|alpha, beta, file| {
        let a = project(alpha, ENABLED)?;
        let b = project(beta, ENABLED)?;
        let first = a.start_workflow(file, "Same request", false)?;
        let second = b.start_workflow(file, "Same request", false)?;
        let left = a.store.write(|db| db.start(&first))?;
        let right = b.store.write(|db| db.start(&second))?;
        assert_ne!(left, right);
        let call = json!({"session_id":"offline", "call_id":"choose", "args":{"questions":[
            {"header":"Storage", "question":"Which database?", "multiSelect":false, "options":[{"label":"SQLite"},{"label":"MySQL"}]}
        ]}});
        let answers = json!([{"header":"Storage","selected":["SQLite"],"other":null}]);
        let ask = |rt, task, run| decision::request(rt, task, run, &json!({}), &call);
        let question = ask(&a, &first, &left)?;
        let peer = ask(&b, &second, &right)?;
        let waiting = decision::park(&a, &first, &left)?;
        assert!(a.stop_workflow(&first.id, first.revision + 1).is_err());
        let receipt = Runtime::open(alpha)?.stop_workflow(&first.id, first.revision)?;
        assert_eq!(receipt["status"], "cancelled");
        assert!(
            decision::answer(&a, &waiting, string(&question, "request_id")?, &answers).is_err()
        );
        assert!(ask(&a, &first, &left).is_err());
        let active = b.store.read(|db| db.active_runs())?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["id"], right);
        let other = decision::park(&b, &second, &right)?;
        assert!(decision::answer(&b, &other, string(&question, "request_id")?, &answers).is_err());
        decision::answer(&b, &other, string(&peer, "request_id")?, &answers)?;
        assert_eq!(
            b.store
                .read(|db| db.next())?
                .context("peer did not resume")?
                .id,
            second.id
        );
        drop(a);
        let reopened = Runtime::open(alpha)?;
        assert_eq!(reopened.store.get(&first.id)?.phase, "cancelled");
        assert!(reopened.store.read(|db| db.next())?.is_none());
        assert!(reopened.store.read(|db| db.active_runs())?.is_empty());
        Ok(())
    })
}
