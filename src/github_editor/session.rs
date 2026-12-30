//! Isolated Pi RPC session runner for root `github_editor` and delegated
//! editor workers.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::context;
use super::contract::{
    AssetRef, EditorComment, PreparedDraft, PublicationSubmission, PublicationTarget,
    SubtaskResult, validate_asset_id,
};
use super::delegation;
use super::diagnostics;
use super::publication;
use super::tools;
use super::visuals::{
    CurlReleaseTransport, RenderedVisual, inspect_visual, parse_visual_request, render_to_dir,
    upload_release_asset,
};
use crate::github::discussions as gh_app;

use crate::store::{EditorJob, EditorJobStatus, Task};
use crate::{Runtime, string};

const ROOT_ROLE_CARD: &str = include_str!("../../assets/github-editor/editor.md");
const WORKER_ROLE_CARD: &str = include_str!("../../assets/github-editor/worker.md");
const SESSION_TIMEOUT_SECS: u64 = 300;

pub(crate) enum SessionOutcome {
    Published {
        session_id: Option<String>,
        remote_url: String,
    },
    SubtaskCompleted,
}

struct ToolState {
    visuals_dir: TempDir,
    rendered: BTreeMap<String, RenderedVisual>,
    inspected: BTreeMap<String, String>,
    research: Option<String>,
    discussion: Option<String>,
    prepared: PreparedDraft,
    published_url: Option<String>,
    subtask_done: bool,
    tools: Vec<String>,
    submit_called: bool,
    validation: &'static str,
    remote_action: &'static str,
}

impl ToolState {
    fn new() -> Result<Self> {
        Ok(Self {
            visuals_dir: tempfile::Builder::new()
                .prefix("orbita-editor-visuals-")
                .tempdir()?,
            rendered: BTreeMap::new(),
            inspected: BTreeMap::new(),
            research: None,
            discussion: None,
            prepared: PreparedDraft::default(),
            published_url: None,
            subtask_done: false,
            tools: Vec::new(),
            submit_called: false,
            validation: "not_run",
            remote_action: "none",
        })
    }
}

/// Only the root resumes Pi history. None forces --no-session on every worker turn.
pub(super) fn session_file(rt: &Runtime, job: &EditorJob) -> Option<PathBuf> {
    job.parent_id.is_none().then(|| {
        rt.store
            .directory
            .join("sessions")
            .join("github_editor")
            .join(format!("workflow-{}.jsonl", job.task_id))
    })
}

fn session_role<'a>(
    rt: &Runtime,
    job: &EditorJob,
    definition: &'a Value,
) -> Result<(crate::settings::AgentConfig, String, Option<&'a Value>)> {
    // The publisher is a host job. Only a delegated brief can select a workflow role.
    if job.parent_id.is_none() {
        return Ok((
            rt.settings.agent("github_editor"),
            ROOT_ROLE_CARD.to_owned(),
            None,
        ));
    }
    ensure!(
        job.event_type == "workflow_delegated_edit",
        "A workflow editor worker requires a fresh assignment."
    );
    if job.role.is_empty() {
        return Ok((
            rt.settings.agent("default"),
            WORKER_ROLE_CARD.to_owned(),
            None,
        ));
    }
    let role = definition["roles"]
        .get(&job.role)
        .context("Unknown workflow editor role.")?;
    let prompt = string(role, "prompt")?;
    let profile = crate::workflow::roles::model_profile(&rt.settings, role["model"].as_str())?;
    Ok((
        crate::workflow::roles::role_agent(&rt.settings, &profile, Some(&job.role), role)?,
        format!("{WORKER_ROLE_CARD}\n\n{prompt}"),
        role.get("tools"),
    ))
}

/// Run a root or delegated `github_editor` job in its own Pi RPC session.
pub(crate) fn run_job(rt: &Runtime, job: &EditorJob, task: &Task) -> Result<SessionOutcome> {
    let is_root = job.parent_id.is_none();
    let expected = job
        .source_digest
        .as_deref()
        .context("Missing Editor source digest.")?;
    super::require_source(rt, &job.task_id, job.source_version, expected)?;
    let cfg = &rt.settings.github_editor;
    ensure!(cfg.enabled, "GitHub Editor is disabled.");
    let repo = cfg
        .repository()
        .context("Set github_editor.repository in .loop.toml.")?;

    let (agent, instructions, role_tools) = session_role(rt, job, task.workflow_definition()?)?;
    let mut ops = tools::tool_definitions(task, is_root)?;
    ops.extend(
        crate::workflow::tools::schemas(task)
            .into_iter()
            .filter(|tool| {
                matches!(tool["name"].as_str(), Some("thread_read" | "thread_list"))
                    || (is_root && tool["name"] == "orchestrator_capabilities")
            }),
    );

    let session_file = session_file(rt, job);

    let target = context::recommended_target(task);
    let version = context::current_source_version(task);
    let source_digest = expected;
    let review_verdict = context::current_review_verdict(task);

    let prompt = if is_root {
        format!(
            "Prepare the GitHub {target_name} for task {task_id} in {repo} (event {event}, source digest {source_digest}).",
            target_name = target.as_str(),
            task_id = task.id,
            event = job.event_type,
        )
    } else {
        job.brief
            .clone()
            .context("Missing delegated editor brief.")?
    };

    rt.store.write(|db| {
        db.set_editor_job_status(&job.id, EditorJobStatus::Editing, None, None, None, None)
    })?;

    let mut state = ToolState::new()?;
    state.prepared.target = Some(target);
    if is_root {
        state.prepared.comments = super::journal::carry_comments(rt, task, target, repo)?;
    }

    super::require_source(rt, &job.task_id, job.source_version, expected)?;
    let turn = rt.run_editor_turn(
        &agent,
        &instructions,
        &prompt,
        &ops,
        role_tools,
        session_file.as_deref(),
        Duration::from_secs(if is_root && target == PublicationTarget::Discussion {
            1200
        } else {
            SESSION_TIMEOUT_SECS
        }),
        |tool_name, args| {
            handle_tool(
                rt,
                job,
                task,
                repo,
                version,
                source_digest,
                review_verdict.as_deref(),
                &mut state,
                tool_name,
                args,
            )
        },
    );
    // Observed stop class only. A missing submit_publication does not explain why.
    record_session_diagnostic(rt, job, &state, turn.is_ok())?;
    // The Pi process may exit after the terminating tool has already committed
    // a verified receipt. Do not replay that publication.
    let session_id = match turn {
        Ok((id, _)) => Some(id),
        Err(_) if state.published_url.is_some() || state.subtask_done => None,
        Err(error) => return Err(error),
    };

    if is_root {
        let url = state.published_url.context(if !state.submit_called {
            "GitHub Editor session ended without calling submit_publication."
        } else if state.remote_action == "uncertain" {
            "Publication uncertain: reconcile the remote receipt before retrying."
        } else if state.validation == "failed" {
            "GitHub Editor submission failed validation."
        } else {
            "GitHub Editor submission has no verified receipt."
        })?;
        Ok(SessionOutcome::Published {
            session_id,
            remote_url: url,
        })
    } else {
        ensure!(
            state.subtask_done,
            "Delegated GitHub Editor worker ended without calling submit_subtask_result."
        );
        Ok(SessionOutcome::SubtaskCompleted)
    }
}

fn stage_discussion(draft: &mut PreparedDraft, args: &Value) -> Result<()> {
    let part = string(args, "body")?;
    let (title, body) = if args["append"] == true {
        let title = draft
            .title
            .clone()
            .context("Stage the Discussion title and opening first.")?;
        let prior = draft
            .body
            .as_deref()
            .context("Missing staged Discussion.")?;
        (title, format!("{prior}\n\n{part}"))
    } else {
        (string(args, "title")?.to_owned(), part.to_owned())
    };
    ensure!(
        body.chars().count() <= super::contract::MAX_BODY_CHARS,
        "Discussion exceeds 65000 characters. Shorten the section or use linked material."
    );
    draft.title = Some(title);
    draft.body = Some(body);
    draft.target = Some(PublicationTarget::Discussion);
    Ok(())
}

fn workflow_request(task: &Task, args: &Value) -> Result<(String, String)> {
    use crate::orchestration::delegation::{configure_pool, validate_workflow_assignment};
    let mut context = json!({});
    configure_pool(task, &mut context)?;
    ensure!(
        args.as_object()
            .is_some_and(|fields| fields.keys().all(|key| matches!(
                key.as_str(),
                "focus" | "instructions" | "role" | "references"
            ))),
        "Workflow editor assignments accept only focus, instructions, role and references."
    );
    validate_workflow_assignment(&context, args)?;
    let role = args["role"].as_str().unwrap_or_default().to_owned();
    let mut brief = format!(
        "{}\n{}",
        string(args, "focus")?,
        string(args, "instructions")?
    );
    if let Some(references) = args.get("references") {
        brief.push_str(&format!("\nReference locators: {references}"));
    }
    ensure!(
        crate::redact(&brief) == brief,
        "Remove private credentials from the editor assignment."
    );
    Ok((brief, role))
}

#[allow(clippy::too_many_arguments)]
fn handle_tool(
    rt: &Runtime,
    job: &EditorJob,
    task: &Task,
    repo: &str,
    version: i64,
    source_digest: &str,
    review_verdict: Option<&str>,
    state: &mut ToolState,
    name: &str,
    args: &Value,
) -> Result<Value> {
    super::require_source(rt, &job.task_id, version, source_digest)?;
    state.tools.push(name.to_owned());
    rt.store
        .write(|db| db.checkpoint_editor_tools(job, &state.tools))?;
    let is_root = job.parent_id.is_none();
    ensure!(
        is_root || tools::brief_tool_allowed(name) || matches!(name, "thread_read" | "thread_list"),
        "Tool '{name}' is unavailable to a brief-only editor worker."
    );
    ensure!(
        state.published_url.is_none() && !state.subtask_done,
        "This editor turn already completed."
    );
    let text_ok = |value: Value| Ok(json!({"text": value.to_string()}));
    match name {
        "orchestrator_capabilities" if is_root => {
            let mut capabilities = crate::workflow::tools::call(
                rt,
                task,
                "",
                "github_editor",
                &json!({}),
                &json!({"name":name,"args":args}),
            )?;
            text_ok(json!({"roles":capabilities["roles"].take(),
                "delegation":{"tool":"delegate_editor","role_required":false,"references":true}}))
        }
        "thread_read" | "thread_list" => text_ok(
            rt.store
                .read(|db| context::thread_view(db, task, source_digest, name, args))?,
        ),
        "read_task_context" => {
            let existing = rt
                .store
                .read(|db| db.latest_publication(&task.id, None))?
                .map(serde_json::to_value)
                .transpose()?;
            let linked_issues = rt
                .store
                .read(|db| db.brainstorm_implementations(task))
                .unwrap_or_default();
            let mut ctx = context::task_context_json(task, existing.as_ref(), &linked_issues);
            ctx["source_digest"] = json!(source_digest);
            if task.mode.is_development()
                && let Some(number) = task
                    .issue
                    .or_else(|| existing.as_ref()?.get("remote_number")?.as_i64())
            {
                ctx["linked_issue"] =
                    publication::issue_context(rt, task, repo, source_digest, number)?;
            }
            ctx["confirmed_event_id"] = json!(rt.store.read(|db| db.editor_confirmed_event(task))?);
            // Expose only the public facts. The local checkout, user identities,
            // draft diff and operator-only diagnostics stay with the host.
            let facts = rt
                .store
                .read(|db| crate::brainstorming::observe(db, task))?;
            ctx["delivery_states"] = facts["states"].clone();
            ctx["unresolved_count"] = json!(crate::array_items(&facts["unresolved"]).count());
            ctx["goal_statuses"] = json!(
                crate::array_items(&facts["goals"])
                    .map(|goal| json!({"id":goal["id"],"status":goal["status"]}))
                    .collect::<Vec<_>>()
            );
            text_ok(ctx)
        }
        "read_draft_documents" => {
            let path = args["path"].as_str();
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            let limit = args["limit"].as_u64().unwrap_or(20_000) as usize;
            let page = context::read_draft_page(task, path, offset, limit, source_digest)?;
            text_ok(serde_json::to_value(page)?)
        }
        "read_research_materials" => {
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            let limit = args["limit"].as_u64().unwrap_or(20_000) as usize;
            let text = match &state.research {
                Some(text) => text,
                None => state
                    .research
                    .insert(rt.store.read(|db| context::research_materials(db, task))?),
            };
            let page = context::read_research_page(text, offset, limit)?;
            text_ok(serde_json::to_value(page)?)
        }
        "read_review_findings" => text_ok(context::read_review_findings(task)),
        "read_publication" if args["view"] == "staged" && is_root => {
            let staged = serde_json::to_string(&state.prepared)?;
            let page = context::paginate_text(
                "staged",
                &staged,
                args["offset"].as_u64().unwrap_or(0) as usize,
                args["limit"].as_u64().unwrap_or(20_000) as usize,
            )?;
            text_ok(serde_json::to_value(page)?)
        }
        "read_publication" if args["view"] == "discussion" => {
            ensure!(
                context::recommended_target(task) == PublicationTarget::Discussion,
                "Only brainstorming tasks have Discussion history."
            );
            let text = match &state.discussion {
                Some(text) => text,
                None => state.discussion.insert(publication::discussion_context(
                    rt,
                    task,
                    repo,
                    source_digest,
                )?),
            };
            let page = context::paginate_text(
                "discussion",
                text,
                args["offset"].as_u64().unwrap_or(0) as usize,
                args["limit"].as_u64().unwrap_or(20_000) as usize,
            )?;
            text_ok(serde_json::to_value(page)?)
        }
        "read_publication" => {
            let receipts = rt.store.read(|db| {
                let mut items = serde_json::to_value(db.list_publications(&task.id)?)?;
                for item in items.as_array_mut().context("Invalid publication list.")? {
                    item["verification"] =
                        db.meta(&format!("editor_receipt:{}", string(item, "id")?))?;
                }
                Ok(items)
            })?;
            text_ok(receipts)
        }
        "render_visual" => {
            let _ = rt.store.write(|db| {
                db.set_editor_job_status(
                    &job.id,
                    EditorJobStatus::Visualizing,
                    None,
                    None,
                    None,
                    None,
                )
            });
            let req = parse_visual_request(args)?;
            let visual = render_to_dir(
                &req.asset_id,
                &req.html,
                req.options,
                state.visuals_dir.path(),
                Some(&rt.stop),
            )?;
            let payload = json!({
                "asset_id": visual.asset_id,
                "title": req.title,
                "width": visual.width,
                "height": visual.height,
                "byte_len": visual.byte_len,
                "digest": visual.digest,
            });
            let _ = rt.store.write(|db| {
                db.upsert_editor_asset(
                    &task.id,
                    version,
                    &visual.asset_id,
                    &visual.digest,
                    "rendered",
                    None,
                    None,
                    None,
                    None,
                )
            });
            state.rendered.insert(visual.asset_id.clone(), visual);
            text_ok(payload)
        }
        "inspect_visual" => {
            let asset_id = string(args, "asset_id")?;
            validate_asset_id(asset_id)?;
            let visual = state
                .rendered
                .get(asset_id)
                .with_context(|| format!("Visual '{asset_id}' has not been rendered yet."))?;
            let inspection = inspect_visual(asset_id, &visual.path)?;
            state
                .inspected
                .insert(asset_id.to_owned(), inspection.digest);
            Ok(json!({
                "text": inspection.payload.to_string(),
                "image_base64": inspection.image_base64,
                "mime_type": "image/png",
            }))
        }
        "upload_asset" if is_root => {
            let asset_id = string(args, "asset_id")?;
            validate_asset_id(asset_id)?;
            let alt = args["alt"].as_str().map(str::to_owned);
            let visual = state
                .rendered
                .get(asset_id)
                .with_context(|| format!("Render visual '{asset_id}' before uploading."))?;
            ensure!(
                state.inspected.get(asset_id) == Some(&visual.digest),
                "Inspect the current render with inspect_visual before uploading {asset_id}."
            );
            if let Some(cached) = rt
                .store
                .read(|db| db.find_editor_asset(&task.id, version, &visual.digest))?
                && cached.status == "uploaded"
                && let Some(url) = cached.remote_url
            {
                state.prepared.assets.retain(|a| a.id != asset_id);
                state.prepared.assets.push(AssetRef {
                    id: asset_id.to_owned(),
                    url: url.clone(),
                    alt,
                });
                return text_ok(json!({"asset_id": asset_id, "url": url, "reused": true}));
            }
            let png_bytes = fs::read(&visual.path)?;
            let token = gh_app::installation_token(rt, repo, "contents")?;
            let guard = || super::mutation_guard(rt, &task.id, version, source_digest);
            let transport = CurlReleaseTransport {
                before_write: &guard,
                stop: Some(&rt.stop),
                token: &token,
            };
            let uploaded =
                upload_release_asset(&transport, repo, &task.id, version, asset_id, &png_bytes)?;
            rt.store.write(|db| {
                db.upsert_editor_asset(
                    &task.id,
                    version,
                    asset_id,
                    &uploaded.digest,
                    "uploaded",
                    Some(uploaded.release_id),
                    Some(&uploaded.asset_name),
                    Some(&uploaded.remote_url),
                    None,
                )
            })?;
            state.prepared.assets.retain(|a| a.id != asset_id);
            state.prepared.assets.push(AssetRef {
                id: asset_id.to_owned(),
                url: uploaded.remote_url.clone(),
                alt,
            });
            text_ok(json!({
                "asset_id": asset_id,
                "url": uploaded.remote_url,
                "asset_name": uploaded.asset_name,
                "release_id": uploaded.release_id,
            }))
        }
        "delegate_editor" if is_root => {
            let (brief, role) = workflow_request(task, args)?;
            let child = rt.store.write(|db| {
                let child = db.enqueue_editor_subtask(&job.id, &brief, &role)?;
                db.set_editor_job_status(
                    &job.id,
                    EditorJobStatus::Delegating,
                    None,
                    None,
                    None,
                    None,
                )?;
                Ok(child)
            })?;
            text_ok(json!({
                "subtask_id":child.id,"status":child.status.as_str(),"depth":child.depth,
                "role":(!child.role.is_empty()).then_some(&child.role)
            }))
        }
        "collect_editor_results" if is_root => {
            // Execute any pending subtasks in parallel so the root editor gets
            // complete results within the same editorial session.
            let pending: Vec<EditorJob> = rt
                .store
                .read(|db| db.list_editor_subtasks(&job.id))?
                .into_iter()
                .filter(|j| {
                    matches!(
                        j.status,
                        EditorJobStatus::Pending | EditorJobStatus::RetryWait
                    )
                })
                .collect();
            if !pending.is_empty() {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = pending
                        .iter()
                        .map(|sub| {
                            scope.spawn(move || {
                                if let Err(err) = run_job(rt, sub, task) {
                                    let _ = delegation::fail_subtask(
                                        rt,
                                        &sub.id,
                                        &super::recovery::format_safe_error(&err),
                                    );
                                }
                            })
                        })
                        .collect();
                    for handle in handles {
                        let _ = handle.join();
                    }
                });
            }
            text_ok(delegation::collect_subtasks(rt, &job.id)?)
        }
        "prepare_discussion" if is_root => {
            ensure!(
                context::recommended_target(task) == PublicationTarget::Discussion,
                "Expected a brainstorming Discussion."
            );
            stage_discussion(&mut state.prepared, args)?;
            text_ok(
                json!({"staged": "discussion","characters":state.prepared.body.as_deref().unwrap_or_default().chars().count()}),
            )
        }
        "prepare_issue" if is_root => {
            ensure!(
                context::recommended_target(task) == PublicationTarget::Issue,
                "Expected a development Issue."
            );
            state.prepared.target = Some(PublicationTarget::Issue);
            state.prepared.title = Some(string(args, "title")?.to_owned());
            state.prepared.body = Some(string(args, "body")?.to_owned());
            text_ok(json!({"staged": "issue"}))
        }
        "prepare_comment" if is_root => {
            let comment: EditorComment = serde_json::from_value(args.clone())?;
            comment.validate(context::recommended_target(task))?;
            let key = comment.key();
            if let Some(existing) = state.prepared.comments.iter_mut().find(|c| c.key() == key) {
                *existing = comment;
            } else {
                state.prepared.comments.push(comment);
            }
            text_ok(json!({"staged_comments": state.prepared.comments.len(),"key":key}))
        }
        "prepare_telegram_summary" if is_root => {
            let summary = string(args, "summary")?.to_owned();
            state.prepared.telegram_summary = Some(summary);
            text_ok(json!({"staged": "telegram_summary"}))
        }
        "submit_publication" if is_root => {
            ensure!(
                state.remote_action != "uncertain",
                "Publication uncertain: stop this turn and reconcile the remote receipt before retrying."
            );
            state.submit_called = true;
            let outcome = (|| -> Result<Value> {
                rt.store.write(|db| {
                    db.set_editor_job_status(
                        &job.id,
                        EditorJobStatus::Publishing,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                let target = match args["target"].as_str() {
                    Some("discussion") => PublicationTarget::Discussion,
                    Some("issue") => PublicationTarget::Issue,
                    _ => state
                        .prepared
                        .target
                        .unwrap_or_else(|| context::recommended_target(task)),
                };
                ensure!(
                    target == context::recommended_target(task),
                    "Publication target does not match task mode."
                );
                ensure!(
                    args["version"] == version && args["source_digest"] == source_digest,
                    "Submit the current source version and digest."
                );
                if target == PublicationTarget::Discussion
                    && task.data["brainstorm_prompt"]["kind"] == "final"
                {
                    ensure!(
                        state.discussion.is_some(),
                        "Read the current Discussion with read_publication(view=discussion) before preparing the final update."
                    );
                }
                ensure!(
                    state.research.is_some(),
                    "Read new workflow events with read_research_materials before submission."
                );
                let title = args["title"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| state.prepared.title.clone())
                    .context("Missing publication title.")?;
                let body = args["body"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| state.prepared.body.clone())
                    .context("Missing publication body.")?;
                let telegram_summary = args["telegram_summary"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| state.prepared.telegram_summary.clone())
                    .context("Missing telegram_summary.")?;
                let assets = if let Some(list) = args.get("assets").and_then(Value::as_array) {
                    serde_json::from_value(Value::Array(list.clone()))?
                } else {
                    state.prepared.assets.clone()
                };
                let comments = state.prepared.comments.clone();
                let submission = PublicationSubmission {
                    task_id: task.id.clone(),
                    target,
                    version,
                    title,
                    body,
                    assets,
                    telegram_summary,
                    source_digest: source_digest.to_owned(),
                    comments,
                };
                rt.store.write(|db| {
                    db.set_editor_job_status(
                        &job.id,
                        EditorJobStatus::Verifying,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                if target == PublicationTarget::Discussion
                    && task.data["brainstorm_prompt"]["kind"] == "final"
                {
                    super::discussion::check_final(
                        &submission.body,
                        task.data["brainstorm_review"].is_object(),
                    )?;
                }
                let receipt = publication::publish_submission(
                    rt,
                    task,
                    &submission,
                    version,
                    source_digest,
                    review_verdict,
                )?;
                let url = receipt.publication.remote_url.clone();
                state.published_url = Some(url.clone());
                Ok(json!({
                    "text": json!({
                        "published": true,
                        "url": url,
                        "reused_remote": receipt.reused_remote,
                        "publication_digest": receipt.publication.publication_digest,
                    }).to_string(),
                    "terminate": true,
                }))
            })();
            match outcome {
                Ok(value) => {
                    state.validation = "passed";
                    state.remote_action = "confirmed";
                    Ok(value)
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    if diagnostics::is_uncertain_message(&message) {
                        state.validation = "passed";
                        state.remote_action = "uncertain";
                    } else if diagnostics::is_validation_message(&message) {
                        state.validation = "failed";
                    } else {
                        state.validation = "not_recorded";
                        state.remote_action = "not_recorded";
                    }
                    Err(error)
                }
            }
        }
        "submit_subtask_result" if !is_root => {
            let result: SubtaskResult = serde_json::from_value(args.clone())
                .context("Invalid submit_subtask_result payload.")?;
            delegation::complete_subtask(rt, &job.id, None, &result)?;
            state.subtask_done = true;
            Ok(json!({
                "text": "Subtask result recorded.",
                "terminate": true,
            }))
        }
        _ => anyhow::bail!("Tool '{name}' is not available in this GitHub Editor role."),
    }
}

fn record_session_diagnostic(
    rt: &Runtime,
    job: &EditorJob,
    state: &ToolState,
    turn_ok: bool,
) -> Result<()> {
    let stop = diagnostics::classify_session(
        turn_ok,
        job.parent_id.is_none(),
        state.submit_called,
        state.published_url.is_some(),
        state.subtask_done,
        state.validation,
        state.remote_action,
    );
    let note = crate::store::EditorAttemptNote {
        n: job.attempts.max(1),
        role: &job.role,
        termination: stop.termination,
        validation: stop.validation,
        tool_sequence: &state.tools,
        remote_action: stop.remote_action,
        observed: stop.observed,
    };
    rt.store
        .write(|db| db.append_editor_attempt(&job.id, &note))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discussion_sections_append_atomically() -> Result<()> {
        let mut draft = PreparedDraft::default();
        let chapter = json!({"append":true,"body":"<details><summary>Tradeoffs</summary>\n\nEvidence\n\n</details>"});
        assert!(stage_discussion(&mut draft, &chapter).is_err());
        stage_discussion(
            &mut draft,
            &json!({"title":"Architecture","body":"Decision"}),
        )?;
        stage_discussion(&mut draft, &chapter)?;
        assert_eq!(
            draft.body.as_deref(),
            Some("Decision\n\n<details><summary>Tradeoffs</summary>\n\nEvidence\n\n</details>")
        );
        let prior = draft.clone();
        assert!(
            stage_discussion(&mut draft, &json!({"append":true,"body":"x".repeat(65000)})).is_err()
        );
        assert_eq!(draft, prior);
        stage_discussion(&mut draft, &json!({"title":"Revision","body":"Revised"}))?;
        assert_eq!(draft.body.as_deref(), Some("Revised"));
        Ok(())
    }

    fn editor_fixture() -> Result<(TempDir, Runtime, Task, EditorJob)> {
        let directory = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            directory.path(),
            r#"
[pi]
model = "test/default"
[pi.agents.github_editor]
model = "test/publisher"
thinking = "high"
[pi.agents.copy_editor]
extends = "github_editor"
description = "Local copy editor"
model = "test/copy"
thinking = "low"
[github_editor]
enabled = true
repository = "acme/repo"
ideas_category_id = "DIC_category"
"#,
        )?;
        let mut snapshot = crate::workflow::config::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/workflows/brainstorming.yaml"),
        )?;
        snapshot["definition"]["roles"]["github_editor"] = json!({
            "model": "copy_editor", "prompt": "Check the assigned section for ambiguous claims.",
            "tools":{"read":"Check line numbers."}
        });
        snapshot["digest"] = json!(crate::orchestration::records::canonical_digest(
            &snapshot["definition"]
        ));
        let task = rt.store.write(|db| {
            db.add_local_mode(
                &crate::brainstorming::spec_from_text("Confidential parent context")?,
                json!({"agent_workflow":snapshot}),
                crate::store::TaskMode::Brainstorming,
            )
        })?;
        super::super::workflow_sync(&rt, &task)?;
        let job = rt
            .store
            .write(|db| db.claim_next_editor_job(crate::now()))?
            .unwrap();
        Ok((directory, rt, task, job))
    }

    fn call_tool(
        rt: &Runtime,
        task: &Task,
        job: &EditorJob,
        name: &str,
        args: Value,
    ) -> Result<Value> {
        handle_tool(
            rt,
            job,
            task,
            "acme/repo",
            job.source_version,
            job.source_digest.as_deref().unwrap(),
            None,
            &mut ToolState::new()?,
            name,
            &args,
        )
    }

    #[test]
    fn github_editor_workflow_role_requires_explicit_delegation() -> Result<()> {
        let (_directory, rt, task, root) = editor_fixture()?;
        let definition = task.workflow_definition()?;
        assert_eq!(root.role, "github_editor");
        let (agent, prompt, tools) = session_role(&rt, &root, definition)?;
        assert!(tools.is_none());
        assert_eq!(agent.model.as_deref(), Some("test/publisher"));
        assert_eq!(agent.thinking.as_deref(), Some("high"));
        assert_eq!(prompt, ROOT_ROLE_CARD);

        let response = call_tool(
            &rt,
            &task,
            &root,
            "delegate_editor",
            json!({
                "focus":"Clarity", "instructions":"Check the introduction", "role":"github_editor"
            }),
        )?;
        let response: Value = serde_json::from_str(string(&response, "text")?)?;
        let child = rt
            .store
            .read(|db| db.get_editor_job(string(&response, "subtask_id")?))?;
        assert_eq!(child.parent_id.as_deref(), Some(root.id.as_str()));
        assert_eq!(child.role, root.role);
        let (agent, prompt, tools) = session_role(&rt, &child, definition)?;
        assert_eq!(tools, Some(&json!({"read":"Check line numbers."})));
        assert_eq!(agent.model.as_deref(), Some("test/copy"));
        assert_eq!(agent.thinking.as_deref(), Some("low"));
        let role_prompt = string(&definition["roles"]["github_editor"], "prompt")?;
        assert_eq!(prompt, format!("{WORKER_ROLE_CARD}\n\n{role_prompt}"));
        assert!(session_file(&rt, &child).is_none());
        for name in ["upload_asset", "submit_publication"] {
            crate::test_support::assert_error(
                call_tool(&rt, &task, &child, name, json!({})),
                "unavailable to a brief-only editor worker",
            );
        }
        Ok(())
    }

    #[test]
    fn editor_projects_only_current_workflow_decisions_and_threads_with_its_name() -> Result<()> {
        use crate::orchestration::dag;
        use crate::workflow::decision;

        let (_directory, rt, initial, _) = editor_fixture()?;
        let (task, run, node) = rt.store.write(|db| {
            let analysts = [json!({"title":"Copy review", "workflow_role":"github_editor", "assignment_generation":0})];
            let data = crate::patch(&initial.data, json!({"research_frame":{"analysts":analysts}}));
            let task = db.test_transition(&initial, "brainstorm_plan", "framed", data, json!({}))?;
            let run = db.start(&task)?;
            dag::sync_research_plan(db, &task, Some(&run), &analysts, &[], false)?;
            let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            Ok((task, run, node))
        })?;
        rt.store.record_todo_list(
            &task,
            &run,
            "research_analyze",
            &node.node_id,
            Some(node.plan_version),
            &json!([{"text":"Check public evidence", "status":"pending"}]),
        )?;
        let source = || rt.store.read(|db| context::source(db, &task));
        let before = source()?;
        let request = decision::request(
            &rt,
            &task,
            &run,
            &json!({"orch_node_id":node.node_id, "assignment_generation":node.generation, "workflow_role":"github_editor"}),
            &json!({"call_id":"choose", "session_id":"copy-review", "args":{"questions":[
                {"header":"Scope", "question":"Which scope?", "multiSelect":false, "options":[{"label":"Local"},{"label":"Remote"}]}
            ]}}),
        )?;
        decision::answer(
            &rt,
            &task,
            string(&request, "request_id")?,
            &json!([{"header":"Scope", "selected":["Local"], "other":null}]),
        )?;
        let current = source()?;
        assert_ne!(before.digest, current.digest);
        rt.store.write(|db| {
            for data in [
                json!({"role":"github_editor"}),
                json!({"workflow_role":"github_editor"}),
                json!({"source":{"workflow_role":"github_editor"}}),
            ] {
                db.event("review", data, Some(&task), Some(&run))?;
            }
            for change in [
                json!({"actor":"github_editor"}),
                json!({"role":"github_editor"}),
                json!({"assignment_generation":1}),
                json!({"generation":task.generation+1}),
                json!({"work_version":node.plan_version+1}),
                json!({"node_id":"invalid"}),
            ] {
                db.event(
                    "decision_requested",
                    crate::patch(&request, change),
                    Some(&task),
                    Some(&run),
                )?;
            }
            Ok(())
        })?;
        let updates = || {
            rt.store
                .read(|db| db.editor_events_since(&task, before.event_id))
        };
        let events = updates()?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["kind"], "decision_requested");
        assert_eq!(events[1]["kind"], "decision_answered");
        assert_eq!(source()?.digest, current.digest);
        let view = |name: &str, args: Value| {
            rt.store.read(|db| {
                context::thread_view(db, &task, &context::source(db, &task)?.digest, name, &args)
            })
        };
        let list = || view("thread_list", json!({"role":"github_editor"}));
        let read = || {
            view(
                "thread_read",
                json!({"thread_id":node.node_id,"view":"messages"}),
            )
        };
        assert_eq!(list()?["threads"][0]["thread_id"], node.node_id);
        let page = read()?;
        assert_eq!(page["role"], "github_editor");
        assert_eq!(page["messages"], json!([]));
        let todos = view(
            "thread_read",
            json!({"thread_id":node.node_id,"view":"todos"}),
        )?;
        assert_eq!(todos["todos"][0]["step"], "Check public evidence");
        rt.store.write(|db| {
            db.execute(
                "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?",
                [&node.node_id],
            )?;
            Ok(())
        })?;
        assert!(updates()?.is_empty());
        assert_eq!(source()?.digest, before.digest);
        assert_eq!(list()?["threads"], json!([]));
        assert!(read().is_err());
        Ok(())
    }

    #[test]
    fn editor_projects_only_a_verified_same_name_hook_receipt() -> Result<()> {
        use crate::store::TaskMode;
        use crate::test_support::{local_runtime, write_script};
        let dir = tempfile::tempdir()?;
        let executable = dir.path().join("hook.mjs");
        write_script(
            &executable,
            include_str!("../workflow/hook_agent/fake-pi.mjs"),
            0o700,
        )?;
        let rt = local_runtime(
            dir.path(),
            &format!(
                "[pi]\nbinary={executable:?}\nmodel='fixture/critic'\n[checks.unit]\nargv=['true']\n"
            ),
        )?;
        let mut snapshot = crate::workflow::builtin(TaskMode::Development)?;
        snapshot["definition"]["roles"]["developer"]["hooks"]["after_agent"][0] =
            json!({"handler":"agent:github_editor"});
        snapshot["definition"]["roles"]["github_editor"] =
            json!({"prompt":"Find independent counterexamples"});
        snapshot["digest"] = json!(crate::orchestration::records::canonical_digest(
            &snapshot["definition"]
        ));
        let (task, run) = rt.store.write(|db| {
            let task = db.add_local(
                &crate::settings::spec_from_text("Review crash recovery")?,
                json!({"agent_workflow":snapshot}),
            )?;
            let task =
                db.test_transition(&task, "implement", "planned", Value::Null, Value::Null)?;
            let run = db.start(&task)?;
            let author =
                json!({"phase":"implement", "role":"developer", "session_id":"author-session"});
            db.event("pi_session", author.clone(), Some(&task), Some(&run))?;
            db.event(
                "agent_reply",
                crate::patch(&author, json!({"text":"secret evidence"})),
                Some(&task),
                Some(&run),
            )?;
            Ok((task, run))
        })?;
        let verdict = json!({"passed":false,"feedback":"Need a restart test"});
        fs::write(rt.root.join("verdict"), verdict.to_string())?;
        let before = rt.store.read(|db| context::source(db, &task))?;
        let error = crate::workflow::lifecycle::agent(
            &rt,
            &task,
            &run,
            "implement",
            &json!({"session_id":"author-session","candidate":"secret evidence"}),
            "after_agent",
            &rt.root.join("author.jsonl"),
            &rt.root,
            "fixture/critic",
        )
        .unwrap_err();
        assert!(
            error.is::<crate::workflow::lifecycle::RevisionRequired>(),
            "{error:#}"
        );
        rt.store.write(|db| {
            let events = db.editor_events_since(&task, before.event_id)?;
            let receipt = events
                .iter()
                .find(|row| row["kind"] == "workflow_hook_agent_settled")
                .context("Missing hook evidence")?;
            let data = &receipt["data"];
            assert_eq!(data["result"], verdict);
            let current = context::source(db, &task)?;
            let page = context::thread_view(
                db,
                &task,
                &current.digest,
                "thread_list",
                &json!({"role":"github_editor"}),
            )?;
            assert_eq!(page["threads"][0]["thread_id"], data["session_id"]);
            assert!(page["threads"][0].get("node_id").is_none());
            let read = context::thread_view(
                db,
                &task,
                &current.digest,
                "thread_read",
                &json!({"thread_id":data["session_id"],"view":"messages"}),
            )?;
            assert_eq!(read["role"], "github_editor");
            assert_eq!(read["thread_id"], data["session_id"]);
            assert!(read["messages"].as_array().unwrap().is_empty());
            assert!(read.get("source").is_none());
            for change in [
                json!({"actor":"github_editor"}),
                json!({"session_id":"other"}),
                json!({"result":{"passed":true}}),
            ] {
                db.event(
                    "workflow_hook_agent_settled",
                    crate::patch(data, change),
                    Some(&task),
                    Some(&run),
                )?;
            }
            assert_eq!(db.editor_events_since(&task, before.event_id)?, events);
            assert_eq!(context::source(db, &task)?.digest, current.digest);
            Ok(())
        })
    }

    #[test]
    fn workflow_editors_delegate_fresh_briefs_with_frozen_roles() -> Result<()> {
        let (_directory, rt, task, job) = editor_fixture()?;
        let definition = crate::workflow::task_definition(&task)?;
        let (_, root_prompt, _) = session_role(&rt, &job, definition)?;
        assert!(!root_prompt.contains("pass_context"));
        let ops = tools::tool_definitions(&task, true)?;
        let delegate = ops
            .iter()
            .find(|op| op["name"] == "delegate_editor")
            .unwrap();
        let props = &delegate["parameters"]["properties"];
        assert!(props.get("pass_context").is_none() && props.get("document_paths").is_none());
        assert!(props["references"].is_object());
        let roles = props["role"]["enum"].as_array().unwrap();
        assert!(roles.contains(&json!("tech")) && !roles.contains(&json!("copy_editor")));
        assert!(!delegate.to_string().contains("prompt"));
        let call =
            |job: &EditorJob, name: &str, args: Value| call_tool(&rt, &task, job, name, args);
        let args = json!({"focus":"Review","instructions":"Check claims","role":"tech",
            "references":[{"thread_id":"root","message_id":7}]});
        for invalid in [
            json!({"pass_context":true}),
            json!({"pass_context":false}),
            json!({"pass_context":"false"}),
            json!({"pass_context":null}),
            json!({"pass_context":0}),
            json!({"document_paths":["secret.md"]}),
            json!({"role":"copy_editor"}),
            json!({"context":"fork"}),
            json!({"references":[{"text":"inline"}]}),
        ] {
            assert!(call(&job, "delegate_editor", crate::patch(&args, invalid)).is_err());
        }
        let capability = call(&job, "orchestrator_capabilities", json!({}))?;
        let result: Value = serde_json::from_str(string(&capability, "text")?)?;
        assert_eq!(result["delegation"]["tool"], "delegate_editor");
        assert!(
            crate::array_items(&result["roles"])
                .any(|r| r["id"] == "tech" && r["description"].is_string())
        );
        assert!(
            crate::array_items(&result["roles"])
                .all(|r| r.get("prompt").is_none() && r["id"] != "copy_editor")
        );
        let response = call(&job, "delegate_editor", args)?;
        let response: Value = serde_json::from_str(string(&response, "text")?)?;
        assert!(response.get("pass_context").is_none());
        let child = rt
            .store
            .read(|db| db.get_editor_job(string(&response, "subtask_id")?))?;
        assert!(serde_json::to_value(&child)?.get("pass_context").is_none());
        assert_eq!(child.role, "tech");
        let brief = child.brief.as_deref().unwrap();
        assert!(brief.contains("Check claims") && brief.contains("message_id"));
        assert!(!brief.contains("Confidential parent context"));
        let (agent, instructions, tools) = session_role(&rt, &child, definition)?;
        assert!(tools.is_none());
        assert_eq!(agent, rt.settings.agent("default"));
        assert!(instructions.contains(string(&definition["roles"]["tech"], "prompt")?));
        assert!(session_file(&rt, &child).is_none());
        for name in [
            "read_task_context",
            "read_publication",
            "delegate_editor",
            "submit_publication",
        ] {
            assert!(call(&child, name, json!({})).is_err());
        }
        let mut old = child.clone();
        old.event_type = "delegated_edit".into();
        assert!(session_role(&rt, &old, definition).is_err());
        old = child.clone();
        old.role = "copy_editor".into();
        assert!(session_role(&rt, &old, definition).is_err());
        let generic = call(
            &job,
            "delegate_editor",
            json!({"focus":"Verify","instructions":"Check risks"}),
        )?;
        let generic: Value = serde_json::from_str(string(&generic, "text")?)?;
        assert!(generic["role"].is_null());
        let generic = rt
            .store
            .read(|db| db.get_editor_job(string(&generic, "subtask_id")?))?;
        let (agent, prompt, tools) = session_role(&rt, &generic, definition)?;
        assert!(tools.is_none());
        assert_eq!(agent, rt.settings.agent("default"));
        assert_eq!(prompt, WORKER_ROLE_CARD);
        rt.store.event(
            "decision_requested",
            json!({"question":"Continue?"}),
            Some(&task),
            None,
        )?;
        assert!(call(&child, "submit_subtask_result", json!({"summary":"stale"})).is_err());
        Ok(())
    }
}
