//! Real Git and library transitions, with only the Pi transport simulated.
mod support;

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime,
    brainstorming::{self, local_actor},
    store::{Store, Task, TaskMode},
    workflow::{actions, config},
    workspace::git_text as git,
};
use serde_json::{Value, json};

const DRAFT: &str = "Six version fixture.";
const REVISION: &str = "Six version fixture. Write version 2";
const STAGED: &str = ".loopllm/candidate-staging/proposal.md";

fn isolated(test: fn() -> Result<()>) -> Result<()> {
    support::isolated("", env::var_os("PATH").context("PATH")?, |home| {
        fs::write(
            home.join("pi"),
            include_str!("fixtures/pi.sh")
                .replace(
                    "/*BRAINSTORM_FIXTURE*/",
                    include_str!("fixtures/brainstorm.cjs"),
                )
                .replacen(
                    "session_file=",
                    "echo started >> \"$HOME/calls\"\nsession_file=",
                    1,
                ),
        )?;
        test()
    })
}

struct Lab {
    repo: PathBuf,
    tree: PathBuf,
    store: Store,
    id: String,
}

impl Lab {
    fn new() -> Result<Self> {
        Self::start(DRAFT, true)
    }
    fn start(brief: &str, tracked: bool) -> Result<Self> {
        Self::start_with_hooks(brief, tracked, "")
    }
    fn with_offer() -> Result<Self> {
        Self::start_with_hooks(
            DRAFT,
            true,
            "hooks:\n  after_workflow:\n    - handler: offer_handoff",
        )
    }
    fn start_with_hooks(brief: &str, tracked: bool, hooks: &str) -> Result<Self> {
        let home = env::current_dir()?;
        let repo = home.join(orbita::id());
        fs::create_dir_all(repo.join("src"))?;
        fs::write(repo.join("src/answer.txt"), "initial\n")?;
        if tracked {
            fs::write(repo.join("proposal.md"), "old\n")?;
        }
        if brief.starts_with("Five design files") {
            for (dir, count) in [("design", 61), ("grilling", 5)] {
                let path = repo.join("docs").join(dir);
                fs::create_dir_all(&path)?;
                fs::write(path.join("README.md"), format!("Original {dir}\n"))?;
                for i in 1..count {
                    fs::write(path.join(format!("{i}.md")), format!("{dir} {i}\n"))?;
                }
            }
            fs::create_dir_all(repo.join("docs/grilling/archive"))?;
            fs::write(repo.join("docs/grilling/archive/kept.md"), "history\n")?;
            fs::write(repo.join("docs/design/flow.bin"), [0, 1, 2, 255])?;
        }
        git(&repo, &["init", "-q", "--template=", "-b", "master"])?;
        git(&repo, &["config", "user.name", "Fixture"])?;
        git(&repo, &["config", "user.email", "fixture@example.invalid"])?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-qm", "baseline"])?;
        fs::write(
            repo.join(".loop.toml"),
            format!(
                r#"
[project]
allowed_paths = ['src/**', 'docs/**', 'proposal.md']
[checks.answer]
argv = ['/bin/sh', '-ec', 'test "$(cat src/answer.txt)" = 42 && echo "ORBITA_ASSERTION answer_value pass 42"']
[pi]
binary = {}
model = "fixture/offline"
"#,
                json!(home.join("pi"))
            ),
        )?;
        let path = repo.join("workflow.yaml");
        fs::write(
            &path,
            format!(
                r#"name: proposal workshop
entry: host
{hooks}
roles:
  host:
    prompt: Write the requested documents.
    hooks:
      after_agent:
        - handler: agent:reviewer
  reviewer:
    prompt: Check each document against the request.
"#
            ),
        )?;
        let rt = Runtime::open(&repo)?;
        ensure!(rt.store.directory.starts_with(home));
        let task = rt.start_workflow(&path, brief, false)?;
        assert_eq!(rt.start_workflow(&path, brief, false)?.id, task.id);
        fs::remove_file(path)?;
        let tree = rt.store.task_worktree_directory(&task)?;
        assert!(tree.is_dir() && !tree.starts_with(&repo));
        Ok(Self {
            repo,
            tree,
            store: rt.store,
            id: task.id,
        })
    }
    fn task(&self) -> Result<Task> {
        self.store.get(&self.id)
    }
    fn intent(&self, intent: Value) -> Result<Task> {
        self.store.update(&self.id, |db| {
            db.record_deliverable_intent(&db.get(&self.id)?, intent, local_actor()?)
        })
    }
    fn grant(&self) -> Result<Task> {
        self.intent(json!({"kind":"direct_paths","paths":["proposal.md"]}))
    }
    fn tick(&self) -> Result<Task> {
        let before = self.task()?;
        let result = Runtime::open(&self.repo)?.run_local_once()?;
        let task = self.task()?;
        if !before.terminal() && task == before {
            let events = self
                .store
                .read(|db| db.events(Some(&self.id), 5, None, None))?;
            anyhow::bail!(
                "No progress from phase {} generation {}: {result:?}, events {events:?}",
                before.phase,
                before.generation
            );
        }
        assert_eq!(self.store.task_worktree_directory(&task)?, self.tree);
        task.workflow_definition()?;
        Ok(task)
    }
    fn done(&self) -> Result<Task> {
        for _ in 0..12 {
            let current = self.tick()?;
            ensure!(
                current.data["action_error"].is_null(),
                "{}",
                current.data["action_error"]
            );
            if current.phase == "done" {
                return Ok(current);
            }
        }
        anyhow::bail!("Task did not finish: {:?}", self.task()?)
    }
    fn approve_and_archive(&self) -> Result<Task> {
        let draft = self.done()?;
        let request = orbita::string(&draft.data["brainstorm_prompt"], "id")?;
        self.decide(request, "approve", None)?;
        let archived = self.done()?;
        assert!(archived.local_archive().and_then(|a| a.path).is_some());
        Ok(archived)
    }
    fn revise(&self, request: &str) -> Result<Task> {
        let spec = brainstorming::spec_from_text(request)?;
        self.store
            .update(&self.id, |db| db.revise(&db.get(&self.id)?, &spec, None))
    }
    fn decide(&self, request: &str, action: &str, reason: Option<&str>) -> Result<Task> {
        self.store.update(&self.id, |db| {
            db.brainstorm_decide(
                &db.get(&self.id)?,
                request,
                action,
                None,
                reason,
                local_actor()?,
            )
        })
    }
    fn confirm(&self, digest: &str) -> Result<Task> {
        let mut actor = local_actor()?;
        actor["preview_digest"] = json!(digest);
        self.store.update(&self.id, |db| {
            brainstorming::confirm_apply(db, &db.get(&self.id)?, actor)
        })
    }
    fn ready(&self) -> Result<()> {
        // Advance only the retry clock, leaving receipts and authority untouched.
        self.store.write(|db| {
            assert_eq!(
                db.execute("UPDATE tasks SET ready_at=0 WHERE id=?1", [&self.id])?,
                1
            );
            Ok(())
        })
    }
}

#[test]
fn changed_and_unmanaged_staged_bytes_survive_spec_replacement() -> Result<()> {
    isolated(|| {
        for unmanaged in [false, true] {
            let lab = Lab::new()?;
            let dir = lab.tree.join(".loopllm/candidate-staging");
            let proposal = dir.join("proposal.md");
            lab.tick()?;
            let original = fs::read(&proposal)?;
            let edit = if unmanaged {
                dir.join("other.txt")
            } else {
                proposal.clone()
            };
            fs::write(&edit, "UNSAVED OPERATOR DRAFT")?;
            lab.revise(REVISION)?;
            let current = lab.tree.join(".loopllm/candidate-staging-r2");
            fs::create_dir_all(&current)?;
            // An identical copy of a retired candidate is still unowned here.
            let foreign = current.join(if unmanaged {
                "other.txt"
            } else {
                "proposal.md"
            });
            fs::write(&foreign, &original)?;
            let show = lab.tick()?;
            assert!(
                show.data["action_error"]["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("operator edits")),
                "{}",
                show.data["action_error"]
            );
            assert_eq!(fs::read(&foreign)?, original);
            fs::rename(&foreign, lab.repo.join("saved-manual-draft"))?;
            lab.ready()?;
            let retried = lab.tick()?;
            assert!(
                retried.data["action_error"].is_null(),
                "{}",
                retried.data["action_error"]
            );
            assert!(fs::read_to_string(current.join("proposal.md"))?.starts_with("# Version 2"));
            assert_eq!(fs::read_to_string(&edit)?, "UNSAVED OPERATOR DRAFT");
            if unmanaged {
                assert_eq!(fs::read(&proposal)?, original);
            }
            assert_eq!(fs::read(lab.tree.join("proposal.md"))?, b"old\n");
        }
        Ok(())
    })
}

#[test]
fn unchanged_staged_revision_advances_and_replaced_direct_grant_is_inert() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        let path = lab.tree.join(STAGED);
        lab.tick()?;
        assert!(fs::read_to_string(&path)?.starts_with("# Version 1"));
        lab.revise(REVISION)?;
        let draft = lab.tick()?;
        assert!(
            draft.data["action_error"].is_null(),
            "{}",
            draft.data["action_error"]
        );
        assert!(fs::read_to_string(path)?.starts_with("# Version 1"));
        assert!(
            fs::read_to_string(lab.tree.join(".loopllm/candidate-staging-r2/proposal.md"))?
                .starts_with("# Version 2")
        );
        let lab = Lab::new()?;
        lab.grant()?;
        let request = "Six version fixture. Draft only. Do not change existing project documents.";
        lab.revise(request)?;
        let show = lab.tick()?;
        assert_eq!(show.data["deliverable_intent"]["request"], request);
        assert_eq!(show.data["deliverable_intent"]["kind"], "draft_only");
        assert!(show.data["deliverable_grant_digest"].is_null());
        assert_eq!(
            show.data["previous_candidate_lineage"]["intent"]["kind"],
            "direct_paths"
        );
        assert_eq!(fs::read(lab.tree.join("proposal.md"))?, b"old\n");
        assert!(
            lab.tree
                .join(".loopllm/candidate-staging-r2/proposal.md")
                .is_file()
        );
        Ok(())
    })
}

#[test]
fn explicit_direct_delivery_after_staged_revision_preserves_the_old_draft() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        lab.tick()?;
        let staged = lab.tree.join(STAGED);
        let original = fs::read(&staged)?;
        lab.revise(REVISION)?;
        lab.grant()?;
        let delivery = lab.done()?;
        assert_eq!(delivery.data["files_applied"]["action"], "direct_paths");
        assert_eq!(
            delivery.data["files_applied"]["commit"],
            git(&lab.tree, &["rev-parse", "HEAD"])?
        );
        assert!(delivery.data["brainstorm_decision"].is_null());
        assert_eq!(fs::read(&staged)?, original);
        assert!(fs::read_to_string(lab.tree.join("proposal.md"))?.starts_with("# Version 2"));
        assert_eq!(fs::read(lab.repo.join("proposal.md"))?, b"old\n");
        Ok(())
    })
}

#[test]
fn retired_direct_candidate_is_not_restored_into_the_project() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        lab.grant()?;
        lab.tick()?;
        let path = lab.tree.join("proposal.md");
        let first = fs::read_to_string(&path)?;
        assert!(first.starts_with("# Version 1"));
        lab.revise(REVISION)?;
        fs::write(&path, "MANUAL SAVE AFTER DIRECT TURN")?;
        let show = lab.tick()?;
        assert!(
            show.data["action_error"].is_null(),
            "{}",
            show.data["action_error"]
        );
        assert_eq!(fs::read_to_string(path)?, "MANUAL SAVE AFTER DIRECT TURN");
        assert!(
            fs::read_to_string(lab.tree.join(".loopllm/candidate-staging-r2/proposal.md"))?
                .starts_with("# Version 2")
        );
        assert!(show.data["previous_candidate_lineage"]["direct"]["proposal.md"].is_string());
        assert_eq!(show.data["previous_candidate_lineage"]["staged"], json!({}));
        Ok(())
    })
}

#[test]
fn only_a_fresh_grant_permits_direct_writes_after_revision() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        let previous = lab.grant()?;
        lab.revise(REVISION)?;
        let renewed = lab.grant()?;
        assert_ne!(
            renewed.data["deliverable_grant_digest"],
            previous.data["deliverable_grant_digest"]
        );
        let show = lab.tick()?;
        assert!(
            show.data["action_error"].is_null(),
            "{}",
            show.data["action_error"]
        );
        assert_eq!(show.data["deliverable_intent"]["revision"], 2);
        assert!(fs::read_to_string(lab.tree.join("proposal.md"))?.starts_with("# Version 2"));
        assert_eq!(fs::read(lab.repo.join("proposal.md"))?, b"old\n");
        Ok(())
    })
}

fn scene(tree: &Path) -> Result<Value> {
    fn files(root: &Path, dir: &Path, out: &mut Value) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let p = entry?.path();
            if p.is_dir() {
                files(root, &p, out)?;
            } else {
                out[p.strip_prefix(root)?.to_str().unwrap()] = json!(fs::read(&p)?);
            }
        }
        Ok(())
    }
    let mut snapshot = json!({"files":{},"index":git(tree,&["ls-files","-s"])?,
        "head":git(tree,&["rev-parse","HEAD"])?,"refs":git(tree,&["for-each-ref","--format=%(refname) %(objectname)"])?});
    files(tree, tree, &mut snapshot["files"])?;
    Ok(snapshot)
}

#[test]
fn a_direct_grant_never_overwrites_tracked_or_untracked_operator_edits() -> Result<()> {
    isolated(|| {
        for tracked in [true, false] {
            let lab = Lab::start(DRAFT, tracked)?;
            for intent in [
                json!({"kind":"direct_paths","paths":["proposal.md"],"scope":"main"}),
                json!({"kind":"direct_paths","paths":["../proposal.md"]}),
                json!({"kind":"direct_paths","paths":["proposal.md"],"request":"unrelated"}),
            ] {
                assert!(lab.intent(intent).is_err());
            }
            lab.grant()?;
            fs::write(lab.tree.join("proposal.md"), "UNSAVED OPERATOR DRAFT")?;
            let before = scene(&lab.tree)?;
            let denied = lab.tick()?;
            let error = &denied.data["action_error"];
            assert!(
                error["message"].as_str().is_some_and(
                    |m| m.contains("proposal.md") && m.to_ascii_lowercase().contains("preserv")
                ),
                "{error}"
            );
            assert!(denied.data["files_applied"].is_null());
            assert!(denied.data["brainstorm_documents"].is_null());
            assert!(!Path::new("calls").exists());
            assert_eq!(scene(&lab.tree)?, before);
        }
        Ok(())
    })
}

fn handoff_token(rt: &Runtime, id: &str) -> Result<Option<String>> {
    let mut offers = actions::list(rt, id)?
        .into_iter()
        .filter(|action| action["input"] == "workflow");
    let Some(offer) = offers.next() else {
        return Ok(None);
    };
    assert!(offers.next().is_none(), "duplicate handoff offer");
    Ok(Some(orbita::string(&offer, "token")?.to_owned()))
}

fn save_target(target: &Path) -> Result<Value> {
    fs::write(
        target,
        json!({
            "name":"import validation", "entry":"author",
            "roles": {
                "author": {"prompt":"Preserve field formatting.", "hooks":{"after_agent":[
                    {"handler":"run_checks"}, {"handler":"agent:auditor"}
                ]}},
                "auditor": {"prompt":"Verify formatting and import behavior."}
            }
        })
        .to_string(),
    )?;
    config::load(target)
}

#[test]
fn approval_without_an_ending_hook_never_offers_a_handoff() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        let rt = Runtime::open(&lab.repo)?;
        let archived = lab.approve_and_archive()?;
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        assert_eq!(lab.store.read(|db| db.all(false))?, [archived]);
        Ok(())
    })
}

#[test]
fn an_archived_document_can_feed_another_document_workflow() -> Result<()> {
    isolated(|| {
        let lab = Lab::with_offer()?;
        let rt = Runtime::open(&lab.repo)?;
        let archived = lab.approve_and_archive()?;
        let token = handoff_token(&rt, &lab.id)?.context("missing archived offer")?;
        let mut followup = archived.workflow_definition()?.clone();
        followup["name"] = json!("release notes");
        followup["hooks"] = json!({});
        followup["roles"]["host"]["prompt"] = json!("Prepare release notes from the source.");
        let target = lab.repo.join("notes.json");
        fs::write(&target, followup.to_string())?;
        let input = json!({"workflow":target, "text":"Document the recovery rule."});
        let child = actions::apply(&rt, &lab.id, &token, &input)?;
        assert_ne!(child.id, archived.id);
        assert_eq!(child.mode, archived.mode);
        assert_eq!(child.workflow_definition()?, &followup);
        assert_eq!(child.data["workflow_source"]["task_id"], archived.id);
        assert_eq!(actions::apply(&rt, &lab.id, &token, &input)?.id, child.id);
        assert_eq!(lab.store.read(|db| db.all(false))?.len(), 2);
        Ok(())
    })
}

#[test]
fn an_invalidated_hook_receipt_revokes_the_offer_and_its_token() -> Result<()> {
    isolated(|| {
        let lab = Lab::with_offer()?;
        let rt = Runtime::open(&lab.repo)?;
        let archived = lab.approve_and_archive()?;
        let token = handoff_token(&rt, &lab.id)?.context("missing archived offer")?;
        let target = lab.repo.join("import-validation.json");
        save_target(&target)?;
        let input = json!({"workflow":target, "text":"Verify field formatting."});
        // A receipt from before archival cannot replace the last success.
        lab.store.write(|db| {
            assert_eq!(
                db.execute(
                    "UPDATE events SET data=json_set(data,'$.receipt.passed',json('false'))
                 WHERE id=(SELECT max(id) FROM events WHERE task_id=?1 AND kind='workflow_hook'
                  AND json_extract(data,'$.event')='after_workflow'
                  AND json_extract(data,'$.receipt.handler')='offer_handoff')
                 AND json_extract(data,'$.receipt.state')='checked'
                 AND json_extract(data,'$.receipt.passed')=1",
                    [&lab.id],
                )?,
                1
            );
            Ok(())
        })?;
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        assert!(actions::apply(&rt, &lab.id, &token, &input).is_err());
        assert_eq!(lab.store.read(|db| db.all(false))?, [archived]);
        Ok(())
    })
}

#[test]
fn approval_is_bound_to_the_current_request_and_only_archives_its_reviewed_bytes() -> Result<()> {
    isolated(|| {
        let lab = Lab::with_offer()?;
        let rt = Runtime::open(&lab.repo)?;
        let original = lab.done()?;
        assert_eq!(original.mode, TaskMode::Brainstorming);
        assert_eq!(original.workflow_definition()?["name"], "proposal workshop");
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        let old_actions = actions::list(&rt, &lab.id)?;
        let old = orbita::string(&original.data["brainstorm_prompt"], "id")?;
        lab.decide(old, "defer", None)?;
        lab.decide(old, "revise", Some("Write version 2"))?;
        let revised = lab.done()?;
        let current = orbita::string(&revised.data["brainstorm_prompt"], "id")?;
        assert_ne!(old, current);
        assert!(lab.decide(old, "approve", None).is_err());
        assert!(!old_actions.is_empty(), "expected a decision action");
        for action in old_actions {
            let token = orbita::string(&action, "token")?;
            let input = match orbita::string(&action, "input")? {
                "none" | "optional_text" => json!({}),
                "text" => json!({"text":"Feedback on the old version"}),
                kind => anyhow::bail!("unexpected input before approval: {kind}"),
            };
            assert!(actions::apply(&rt, &lab.id, token, &input).is_err());
        }
        assert_eq!(lab.task()?.generation, revised.generation);
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        let approved = lab.decide(current, "approve", None)?;
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        let receipt = &approved.data["brainstorm_decision"];
        assert_eq!(receipt["action"], "approve");
        assert_eq!(receipt["digest"], revised.data["brainstorm_digest"]);
        assert_eq!(
            receipt["candidate_id"],
            revised.data["work_state"]["candidate_id"]
        );
        let archived = lab.done()?;
        assert_eq!(archived.data["brainstorm_decision"], *receipt);
        assert!(archived.local_archive().and_then(|a| a.path).is_some());
        assert!(archived.data["files_applied"].is_null());
        assert!(archived.data["brainstorm_publication"].is_null());
        assert!(
            lab.store
                .read(|db| db.list_publications(&lab.id))?
                .is_empty()
        );
        for (version, snapshot) in [(1, original), (2, revised)] {
            let dir = lab.repo.join(format!("export-{version}"));
            lab.store
                .read(|db| brainstorming::export_version(db, &archived, version, &dir))?;
            let body = fs::read_to_string(dir.join("proposal.md"))?;
            assert_eq!(body, snapshot.data["brainstorm_documents"]["proposal.md"]);
            assert!(body.starts_with(&format!("# Version {version}")));
        }
        assert_eq!(fs::read(lab.tree.join("proposal.md"))?, b"old\n");
        assert_eq!(fs::read(lab.repo.join("proposal.md"))?, b"old\n");
        let calls = fs::read("calls")?;
        let token = handoff_token(&rt, &lab.id)?.context("missing handoff after archive")?;
        let target = lab.repo.join("import-validation.json");
        let brief = "Apply the approved format. Preserve display behavior. File imports retain leading zeros.";
        let input = json!({"workflow": target, "text": brief});
        let handoff = || actions::apply(&rt, &lab.id, &token, &input);
        assert!(actions::apply(&rt, &lab.id, &token, &json!({"text":brief})).is_err());
        assert!(handoff().is_err(), "missing workflow file accepted");
        assert_eq!(
            lab.store.read(|db| db.all(false))?.as_slice(),
            std::slice::from_ref(&archived)
        );
        let selected = save_target(&target)?;
        let child = handoff().context("first handoff to selected workflow")?;
        assert_ne!(child.id, lab.id);
        assert_eq!(child.mode, TaskMode::Development);
        assert_eq!(child.workflow_definition()?["name"], "import validation");
        assert_eq!(child.data["agent_workflow"], selected);
        assert_eq!(child.spec["objective"], brief);
        assert_eq!(
            child.data["acceptance_items"],
            json!([{"id":1,"text":brief}])
        );
        assert_eq!(
            child.data["workflow_source"]["workflow_digest"],
            archived.data["agent_workflow_digest"]
        );
        let origin = &child.data["approved_design"];
        assert_eq!(origin["task_id"], lab.id);
        assert_eq!(origin["version"], 2);
        assert_eq!(origin["digest"], archived.data["brainstorm_digest"]);
        assert_eq!(origin["documents"], archived.data["brainstorm_documents"]);
        assert_eq!(origin["decision"], *receipt);
        assert_eq!(origin["candidate_id"], receipt["candidate_id"]);
        assert_eq!(origin["acceptance_items"], child.data["acceptance_items"]);
        assert_eq!(
            handoff()
                .context("retry with the same token and workflow")?
                .id,
            child.id
        );
        assert_eq!(lab.store.read(|db| db.all(false))?.len(), 2);
        assert_eq!(lab.store.task_worktree_directory(&child)?, lab.tree);
        assert_eq!(git(&lab.repo, &["worktree", "list"])?.lines().count(), 2);
        assert_eq!(fs::read("calls")?, calls);

        // A late correction invalidates an already queued handoff before Pi gets any work.
        lab.store.write(|db| {
            db.event(
                "research_report_amendment",
                json!({"message":"Withdraw the old rule"}),
                Some(&archived),
                None,
            )
        })?;
        assert!(handoff_token(&rt, &lab.id)?.is_none());
        assert!(handoff().is_err());
        assert_eq!(lab.store.read(|db| db.all(false))?.len(), 2);
        Runtime::open(&lab.repo)?.run_local_once()?;
        let blocked = lab.store.get(&child.id)?;
        assert_eq!(blocked.phase, "blocked");
        assert_eq!(blocked.data["block"]["reason"], "design_evidence_changed");
        assert_eq!(fs::read("calls")?, calls);
        assert_eq!(lab.task()?.data["brainstorm_decision"], *receipt);
        Ok(())
    })
}

#[test]
fn unbound_history_survives_restart_with_its_dirty_checkout_and_no_new_run() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        fs::write(lab.tree.join("unsaved"), "only copy")?;
        let before = scene(&lab.tree)?;
        let history = lab.store.write(|db| {
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest','$.workspace_lifecycle') WHERE id=?", [&lab.id])?;
            db.get(&lab.id)
        })?;
        let rt = Runtime::open(&lab.repo)?;
        assert!(history.workflow_definition().is_err());
        assert!(rt.continue_workspace(&lab.id).is_err());
        assert!(lab.revise(REVISION).is_err());
        rt.run_local_once()?;
        assert_eq!(lab.task()?, history);
        assert!(
            lab.store
                .read(|db| db.events(Some(&lab.id), 1, None, Some("run_started")))?
                .is_empty()
        );
        assert!(!Path::new("calls").exists());
        assert_eq!(scene(&lab.tree)?, before);
        Ok(())
    })
}

#[test]
fn rejection_keeps_hidden_edits_across_restarts_then_cleans_only_its_root() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        let draft = lab.done()?;
        let rt = Runtime::open(&lab.repo)?;
        let other = rt.start_workflow(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/workflows/development.yaml"),
            "Separate queued delivery",
            false,
        )?;
        let keep = rt.store.task_worktree_directory(&other)?;
        let rejected = lab.store.update(&lab.id, |db| {
            brainstorming::reject_root(db, &draft, "End delivery", local_actor()?)
        })?;
        let clean = || Runtime::open(&lab.repo)?.cleanup_ended_worktrees();
        for flag in ["assume-unchanged", "skip-worktree"] {
            git(
                &lab.tree,
                &["update-index", &format!("--{flag}"), "src/answer.txt"],
            )?;
            let file = lab.tree.join("src/answer.txt");
            fs::write(&file, "private edit")?;
            assert_eq!(
                git(
                    &lab.tree,
                    &["status", "--porcelain", "--", "src/answer.txt"]
                )?,
                ""
            );
            assert_eq!(clean()?, 0);
            assert_eq!(fs::read(&file)?, b"private edit");
            fs::write(file, "initial\n")?;
            git(
                &lab.tree,
                &["update-index", &format!("--no-{flag}"), "src/answer.txt"],
            )?;
        }
        let extra = lab.tree.join("unsaved.txt");
        fs::write(&extra, "only copy")?;
        assert_eq!(clean()?, 0);
        assert_eq!(fs::read(&extra)?, b"only copy");
        assert!(lab.store.task_has_worktree(&rejected));
        fs::remove_file(extra)?;
        assert_eq!(clean()?, 1);
        let removed = lab.task()?;
        assert!(lab.store.task_settlement(&removed).is_settled());
        assert_eq!(
            removed.data["worktree_retention"]["removal_proof"]["cause"],
            "root_rejection"
        );
        assert!(!lab.tree.exists());
        assert_eq!(clean()?, 0);
        assert!(keep.is_dir());
        Ok(())
    })
}

#[test]
fn only_a_proven_target_merge_cleans_an_unlocked_clean_checkout_once() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        lab.grant()?;
        let done = lab.done()?;
        let head = orbita::string(&done.data, "candidate")?;
        let clean = || Runtime::open(&lab.repo)?.cleanup_ended_worktrees();
        git(&lab.repo, &["branch", "decoy", head])?;
        assert_eq!(clean()?, 0);
        git(&lab.repo, &["merge", "--squash", head])?;
        git(&lab.repo, &["commit", "-qm", "squash without proof"])?;
        assert_eq!(clean()?, 0);
        assert!(lab.tree.is_dir());
        let lease = fs::File::open(lab.store.directory.join("worktree-locks").join(&lab.id))?;
        lease.try_lock()?;
        git(&lab.repo, &["merge", "--no-edit", head])?;
        assert_eq!(clean()?, 0);
        drop(lease);
        let extra = lab.tree.join("untracked");
        fs::write(&extra, "pending work")?;
        assert_eq!(clean()?, 0);
        assert_eq!(fs::read(&extra)?, b"pending work");
        fs::remove_file(extra)?;
        let branch = git(&lab.tree, &["symbolic-ref", "HEAD"])?;
        assert_eq!(clean()?, 1);
        assert!(!lab.tree.exists());
        let removed = lab.task()?;
        assert_eq!(
            removed.data["worktree_retention"]["removal_proof"]["cause"],
            "merged"
        );
        assert!(lab.store.task_settlement(&removed).is_settled());
        assert_eq!(git(&lab.repo, &["rev-parse", &branch])?, head);
        assert_eq!(clean()?, 0);
        Ok(())
    })
}

const DOCS: [&str; 5] = [
    "docs/design/README.md",
    "docs/design/charter.md",
    "docs/design/safety.md",
    "docs/design/ledger.md",
    "docs/design/operations.md",
];

fn staged(with_input: bool) -> Result<(Lab, Task)> {
    let lab = Lab::start(
        "Five design files with at least 1 independent review",
        false,
    )?;
    if with_input {
        fs::write(lab.repo.join("reference.md"), "Authorized input\n")?;
        let mut spec = lab.task()?.spec;
        spec["authorized_inputs"] = json!(["reference.md"]);
        lab.store
            .update(&lab.id, |db| db.revise(&db.get(&lab.id)?, &spec, None))?;
    } else {
        lab.tick()?;
        lab.revise("Five design files with at least 1 independent review for the revised brief.")?;
    }
    let intent = json!({"kind":"staged_apply","paths":DOCS,"archive":[
        {"from":"docs/design","to":"docs/grilling/archive/v1/design"},
        {"from":"docs/grilling","to":"docs/grilling/archive/v1/grilling"}
    ]});
    for (from, to) in [
        ("docs/design", "docs/design/nested"),
        ("docs/grilling", "docs/grilling/archive/v1/grilling"),
        ("docs/../design", "docs/archive"),
    ] {
        let mut invalid = intent.clone();
        invalid["archive"][0] = json!({"from":from,"to":to});
        assert!(lab.intent(invalid).is_err());
    }
    lab.intent(intent)?;
    let draft = lab.done()?;
    let preview = &draft.data["apply_preview"];
    assert_eq!(preview["ready"], true, "{preview}");
    let reviews=lab.store.read(|db|{
        let mut q=db.prepare("SELECT session_id,body_json FROM work_records WHERE task_id=?1 AND kind='review' ORDER BY rowid")?;
        Ok(q.query_map([&lab.id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,Value>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(
        reviews
            .iter()
            .map(|r| &r.0)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        3
    );
    assert_eq!(
        reviews
            .iter()
            .map(|r| &r.1["direction"])
            .collect::<Vec<_>>(),
        ["goal", "evidence", "delivery"]
    );
    for (_, review) in reviews {
        assert_eq!(review["candidate_id"], preview["candidate_id"]);
        assert_eq!(review["evidence_digest"], preview["evidence"]);
        assert_eq!(review["coverage"][0]["status"], "met");
    }
    Ok((lab, draft))
}

#[test]
fn stale_digest_and_changed_source_or_staging_invalidate_apply_without_side_effects() -> Result<()>
{
    isolated(|| {
        let (lab, draft) = staged(false)?;
        let preview = &draft.data["apply_preview"];
        let digest = orbita::string(preview, "digest")?;
        let read = || {
            lab.store
                .read(|db| brainstorming::preview_apply(db, &draft))
        };
        let pristine = scene(&lab.tree)?;
        let calls = fs::read("calls")?;
        for _ in 0..2 {
            let view = read()?;
            assert_eq!(view["preview"], *preview);
            assert!(view["authorization"].is_null() && view["files_applied"].is_null());
            assert_eq!(scene(&lab.tree)?, pristine);
        }
        let alias = lab.repo.join("linked-draft");
        fs::hard_link(
            lab.tree.join(".loopllm/candidate-staging").join(DOCS[1]),
            &alias,
        )?;
        assert_eq!(read()?["preview"]["ready"], false);
        fs::remove_file(alias)?;
        assert!(lab.confirm(&"0".repeat(64)).is_err());
        assert_eq!(lab.task()?.generation, draft.generation);
        assert_eq!(scene(&lab.tree)?, pristine);
        for file in [
            lab.tree.join(".loopllm/candidate-staging").join(DOCS[1]),
            lab.tree.join(".loopllm/candidate-staging-r2").join(DOCS[1]),
            lab.tree.join(DOCS[0]),
        ] {
            let original = fs::read(&file)?;
            fs::write(&file, "Manual edit\n")?;
            let changed = scene(&lab.tree)?;
            assert_eq!(read()?["preview"]["ready"], false);
            assert!(lab.confirm(digest).is_err());
            let denied = lab.tick()?;
            assert!(denied.data["apply_authorization"].is_null());
            assert_eq!(scene(&lab.tree)?, changed);
            fs::write(file, original)?;
            assert_eq!(scene(&lab.tree)?, pristine);
        }
        assert_eq!(fs::read("calls")?, calls);
        assert_eq!(preview["totals"]["old"]["documents"], 66);
        assert_eq!(preview["totals"]["new"]["documents"], 5);
        assert_eq!(preview["totals"]["including_archive"]["documents"], 71);
        let archive = preview["archive"].as_array().context("archive")?;
        assert_eq!(archive.len(), 67);
        assert!(
            archive
                .iter()
                .any(|f| f["binary"] == true && f["source"] == "docs/design/flow.bin")
        );
        let auth = lab.confirm(digest)?;
        assert_eq!(auth.phase, "brainstorm_export");
        assert!(auth.data["brainstorm_decision"].is_null());
        let applied = lab.done()?;
        let receipt = &applied.data["files_applied"];
        assert_eq!(receipt["digest"], digest);
        assert_eq!(receipt["commit"], git(&lab.tree, &["rev-parse", "HEAD"])?);
        assert_eq!(
            preview["tree"],
            git(&lab.tree, &["rev-parse", "HEAD^{tree}"])?
        );
        assert_eq!(pristine["head"], git(&lab.tree, &["rev-parse", "HEAD^"])?);
        assert_eq!(pristine["head"], git(&lab.repo, &["rev-parse", "HEAD"])?);
        for row in archive {
            let source = orbita::string(row, "source")?;
            let dest = format!(
                "docs/grilling/archive/v1/{}",
                source.strip_prefix("docs/").unwrap()
            );
            assert_eq!(row["path"], dest);
            assert_eq!(
                fs::read(lab.tree.join(dest))?,
                fs::read(lab.repo.join(source))?
            );
            if !DOCS.contains(&source) {
                assert!(!lab.tree.join(source).exists());
            }
        }
        assert_eq!(
            fs::read(lab.tree.join("docs/grilling/archive/kept.md"))?,
            b"history\n"
        );
        assert!(
            !lab.tree
                .join("docs/grilling/archive/v1/grilling/archive")
                .exists()
        );
        for name in DOCS {
            assert!(
                !lab.tree
                    .join(".loopllm/candidate-staging-r2")
                    .join(name)
                    .exists()
            );
            assert_eq!(
                fs::read_to_string(lab.tree.join(".loopllm/candidate-staging").join(name))?,
                draft.data["brainstorm_documents"][name]
            );
            assert_eq!(
                fs::read_to_string(lab.tree.join(name))?,
                draft.data["brainstorm_documents"][name]
            );
        }
        assert_eq!(git(&lab.repo, &["diff", "--name-only", "HEAD"])?, "");
        Ok(())
    })
}

#[test]
fn confirmed_apply_rechecks_the_frozen_input_on_restart() -> Result<()> {
    isolated(|| {
        let (lab, draft) = staged(true)?;
        let preview = &draft.data["apply_preview"];
        let input = &preview["inputs"][0];
        assert_eq!(input["path"], "reference.md");
        let frozen = lab
            .store
            .directory
            .join("workspace-inputs")
            .join(&lab.id)
            .join(input["revision"].to_string())
            .join(orbita::string(input, "sha256")?);
        assert_eq!(fs::read(&frozen)?, b"Authorized input\n");
        let pristine = scene(&lab.tree)?;
        lab.confirm(orbita::string(preview, "digest")?)?;
        fs::remove_file(&frozen)?;
        fs::write(frozen, "Corrupted input\n")?;
        let denied = lab.tick()?;
        let error = &denied.data["action_error"];
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|e| e.to_lowercase().contains("input")),
            "{error}"
        );
        assert!(denied.data["files_applied"].is_null());
        assert_eq!(scene(&lab.tree)?, pristine);
        assert_eq!(
            fs::read(lab.repo.join("reference.md"))?,
            b"Authorized input\n"
        );
        Ok(())
    })
}

#[test]
fn recovery_restores_only_the_last_submitted_candidate_before_the_next_author() -> Result<()> {
    isolated(|| {
        let lab = Lab::new()?;
        let mut draft = lab.done()?;
        fs::write(lab.tree.join("operator-note"), "unsaved")?;
        for version in 2..=6 {
            lab.decide(
                orbita::string(&draft.data["brainstorm_prompt"], "id")?,
                "revise",
                Some(&format!("Write version {version}")),
            )?;
            draft = lab.done()?;
            assert_eq!(draft.data["work_version"], version);
            assert_eq!(fs::read(lab.tree.join("operator-note"))?, b"unsaved");
        }
        for version in 1..=6 {
            let dir = lab.repo.join(format!("history-{version}"));
            lab.store
                .read(|db| brainstorming::export_version(db, &draft, version, &dir))?;
            assert_eq!(
                fs::read_to_string(dir.join("proposal.md"))?,
                format!("# Version {version}\n\nRecovery rule for revision {version}.")
            );
        }
        let before = fs::read("calls")?;
        let link = fs::read(lab.tree.join(".git"))?;
        let registration = git(&lab.repo, &["worktree", "list", "--porcelain"])?;
        let candidate = orbita::string(&draft.data["work_state"], "candidate_id")?;
        lab.decide(
            orbita::string(&draft.data["brainstorm_prompt"], "id")?,
            "revise",
            Some("Write version 7"),
        )?;
        fs::rename(&lab.tree, "missing")?;
        let stopped = lab.tick()?;
        let message = orbita::string(&stopped.data["action_error"], "message")?;
        assert!(
            message.contains("missing but still registered")
                && message.contains("Runtime::continue_workspace")
                && message.contains("Uncommitted edits"),
            "{message}"
        );
        assert!(!lab.tree.exists());
        Runtime::open(&lab.repo)?.continue_workspace(&lab.id)?;
        assert_eq!(fs::read(lab.tree.join(".git"))?, link);
        assert_eq!(
            git(&lab.repo, &["worktree", "list", "--porcelain"])?,
            registration
        );
        let check_restored = || -> Result<()> {
            assert_eq!(fs::read("calls")?, before);
            assert!(!lab.tree.join("operator-note").exists());
            assert_eq!(
                fs::read_to_string(lab.tree.join(STAGED))?,
                draft.data["brainstorm_documents"]["proposal.md"]
            );
            Ok(())
        };
        check_restored()?;
        fs::rename(&lab.tree, "unregistered")?;
        git(
            &lab.repo,
            &["worktree", "unlock", "--", lab.tree.to_str().unwrap()],
        )?;
        git(&lab.repo, &["worktree", "prune", "--expire=now"])?;
        let advance = || -> Result<Task> {
            if lab.task()?.phase == "blocked" {
                lab.store
                    .update(&lab.id, |db| db.retry(&db.get(&lab.id)?))?;
            }
            lab.ready()?;
            lab.tick()
        };
        let recovered = advance()?;
        assert_eq!(recovered.data["worktree_retention"]["restored"], true);
        assert!(
            orbita::string(&recovered.data["action_error"], "message")?.contains("uncommitted")
        );
        check_restored()?;
        let events = lab.store.read(|db| {
            db.events(
                Some(&lab.id),
                10,
                None,
                Some("workspace_candidate_restored"),
            )
        })?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["data"], events[1]["data"]);
        assert_eq!(events[0]["data"]["candidate_id"], candidate);
        assert_eq!(events[0]["data"]["unsaved_edits"], "unavailable");
        advance()?;
        let view: Value = serde_json::from_slice(&fs::read("before-v7.json")?)?;
        assert_eq!(
            view["body"],
            draft.data["brainstorm_documents"]["proposal.md"]
        );
        assert!(orbita::string(&view, "message")?.contains(candidate));
        assert_eq!(
            lab.done()?.data["brainstorm_documents"]["proposal.md"],
            "# Version 7\n\nRecovery rule for revision 7."
        );
        Ok(())
    })
}
