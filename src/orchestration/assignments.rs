//! Evidence produced by an analyst survives a sibling failure and can be checked by the lead.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    records,
    research::{self, Contribution, clean},
    workflow::{self, version},
};
use crate::interaction::Node;
use crate::store::{StaleTask, Task};
use crate::{Runtime, patch, string};

mod branch;
pub(crate) use branch::dispatch as dispatch_children;
pub(crate) mod coordination;
mod dialogue;
pub(crate) mod implementation;
#[cfg(test)]
mod manager {
    mod tests;
}
mod recovery;
#[cfg(test)]
mod workflow_tests;
use dialogue::Discussion;
#[cfg(test)]
pub(crate) use workflow_tests::dispatch as staged_dispatch;

pub(crate) fn dispatch_targets(plan: &Value) -> Vec<Value> {
    let mut targets = Vec::new();
    if let Some(jobs) = plan["analysts"].as_array() {
        for (index, job) in jobs.iter().enumerate() {
            let mut target = json!({"recipient":Node::Analyst(index).key(),"title":research::display_title(job)});
            if let Some(receipt) = job.get("delegation") {
                target["delegation"] = receipt.clone();
            }
            targets.push(target);
        }
    }
    targets
}

pub(crate) fn saved_contribution(
    rt: &Runtime,
    task: &Task,
    run: &str,
    tree: &std::path::Path,
    action: &str,
    role: &str,
    input: &Value,
) -> Result<Contribution> {
    let discussion = Discussion::new(
        rt,
        task,
        run,
        tree,
        std::time::Duration::from_secs(rt.settings.timeout.try_into()?),
    );
    let first = discussion.ask(action, role, input)?;
    if action != "research_analyze"
        || !task.research_phase()
        || first.result["status"] == "delegated"
    {
        return Ok(first);
    }
    if first.result["needs_parent_accept"] == true {
        return discussion.review(input, first);
    }
    Ok(first)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Job {
    Analyze(usize),
    Coordinate(usize),
}

#[cfg(test)]
pub(crate) fn schedule_test(
    rt: &Runtime,
    task: &Task,
    run: &str,
    analysts: &[Value],
    width: usize,
    work: impl Fn(Job) -> Result<Contribution> + Send + Sync + 'static,
) -> Result<Vec<(usize, Contribution)>> {
    use crate::orchestration::{
        dag,
        model::WorkState,
        scheduler::{self, NodeJob},
    };
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    let isolated = coordination::isolated(task);
    rt.store.write(|db| {
        dag::sync_research_plan(db, task, Some(run), analysts, &[], isolated)?;
        Ok(())
    })?;

    let results: Arc<Mutex<Vec<(usize, Contribution)>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = AtomicBool::new(false);
    let watch = scheduler::Watch {
        stop: &stop,
        cancel: Arc::default(),
        timeout: Duration::from_secs(5),
        idle: Duration::MAX,
        grace: Duration::from_secs(1),
    };
    let results_w = results.clone();
    let store_w = rt.store.clone();
    let task_w = task.clone();
    let run_w = run.to_owned();
    let work = Arc::new(work);

    let schedule_res = scheduler::schedule(
        &rt.store,
        task,
        Some(run),
        width,
        Some(()),
        || Ok(Some(())),
        watch,
        move |node_job, work_node| {
            if work_node.parent_id.is_none() {
                if matches!(node_job, NodeJob::ResumeParent(_)) {
                    store_w.write(|db| {
                        dag::transition_state(
                            db,
                            &task_w,
                            Some(&run_w),
                            &work_node.node_id,
                            WorkState::Working,
                            "test_children_complete",
                        )?;
                        Ok(())
                    })?;
                }
                return Ok(());
            }
            let node_key = work_node.node_key.as_deref().unwrap_or_default();
            let Node::Analyst(index) = Node::parse(node_key)
                .with_context(|| format!("Unknown research key {node_key:?}."))?
            else {
                return Ok(());
            };
            let job = match &node_job {
                NodeJob::Execute(_) => Job::Analyze(index),
                NodeJob::Coordinate(_) => Job::Coordinate(index),
                _ => return Ok(()),
            };
            let contribution = work(job)?;
            if matches!(job, Job::Coordinate(_)) {
                return Ok(());
            }
            let res = contribution.result.clone();
            results_w
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((index, contribution));
            store_w.write(|db| {
                dag::sync_research_node_result(
                    db,
                    &task_w,
                    Some(&run_w),
                    &work_node.node_id,
                    WorkState::Completed,
                    Some(&res),
                    "research_synced",
                )?;
                Ok(())
            })?;
            Ok(())
        },
    );

    let summary = schedule_res?;
    if let Some(err) = summary.first_error {
        return Err(err);
    }
    let mut out = std::mem::take(&mut *results.lock().unwrap_or_else(|e| e.into_inner()));
    out.sort_by_key(|&(i, _)| i);
    Ok(out)
}

// Transfer the scheduler's original slot into the same pool as extra leases.
pub(crate) struct Workspace {
    pub root: std::path::PathBuf,
    pub permit: Option<crate::scheduling::Permit>,
}

fn private_research(task: &Task, index: usize) -> bool {
    task.data["research_frame"]["analysts"][index]["independent"] == true
}

// Build both initial and follow-up turns from explicit inputs. The parent
// context can contain its own transcript, assessment and other researchers' briefs.
fn research_input(task: &Task, context: &Value, index: usize, node_id: &str) -> Result<Value> {
    let role = Node::Analyst(index).key();
    let assignment = &task.data["research_frame"]["analysts"][index];
    assignment_input(task, context, &role, assignment, node_id)
}

fn assignment_input(
    task: &Task,
    context: &Value,
    role: &str,
    assignment: &Value,
    node_id: &str,
) -> Result<Value> {
    // Keep scheduler identity and the submitted brief. Do not copy the
    // parent's spec, draft, thread, plan, peer material or operator guidance.
    let mut input = json!({"assignment":assignment});
    input["role_model"] = assignment["role"].clone();
    input["base"] = context["base"].clone();
    input["version"] = context["version"].clone();
    input["role_id"] = json!(role);
    input["orch_node_id"] = json!(node_id);
    input["policy_digest"] = json!(crate::settings::digest(&input["assignment"]));
    input["scheduler_purpose"] = json!("research.assigned");
    input["assignment_key"] = json!("initial");
    super::delegation::configure_workflow(task, &mut input)?;
    Ok(input)
}

fn research(
    rt: &Runtime,
    task: &Task,
    run: &str,
    workspace: Workspace,
    context: &Value,
    analysts: &[Value],
    ideas: &mut [Value],
) -> Result<Vec<(usize, Contribution)>> {
    use crate::orchestration::{
        dag,
        model::WorkState,
        scheduler::{self, NodeJob},
    };
    use std::sync::{Arc, Mutex};

    let timeout = Duration::from_secs(rt.settings.timeout.try_into()?);
    let isolated = coordination::isolated(task);

    let recovered = rt.store.write(|db| {
        records::ensure_current(db, task, run)?;
        for (index, assignment) in analysts.iter().enumerate() {
            if let Some(node) = dag::find_research_node(db, task, &format!("analyst-{index}"))? {
                let generation = assignment["assignment_generation"]
                    .as_u64()
                    .context("Missing assignment generation.")?;
                ensure!(
                    node.generation < generation
                        || (node.generation == generation
                            && (node.work_state != WorkState::Cancelled
                                || assignment["cancelled"] == true)),
                    StaleTask(task.id.clone())
                );
            }
        }
        dag::sync_research_plan(db, task, Some(run), analysts, &[], isolated)?;
        recovery::restore(db, task, run, analysts, ideas)
    })?;
    let state = Arc::new(Mutex::new((ideas.to_vec(), recovered)));
    let worker = rt.research_runtime();
    let watch = scheduler::Watch {
        stop: &rt.stop,
        cancel: worker.stop.clone(),
        timeout: scheduler::watchdog_timeout(timeout),
        idle: Duration::from_secs(rt.settings.pi_idle_timeout.try_into()?) + Duration::from_secs(2),
        grace: Duration::from_secs(2),
    };
    let task_owned = task.clone();
    let context_owned = context.clone();
    let run_owned = run.to_owned();
    let state_w = state.clone();
    let slots = rt.settings.scheduling.host_work_limit as usize;
    let width = if slots > 0 {
        slots
    } else {
        std::thread::available_parallelism().map_or(1, usize::from)
    };

    let schedule_res = scheduler::schedule(
        &rt.store,
        task,
        Some(run),
        width,
        workspace.permit,
        || rt.work_permit(),
        watch,
        move |node_job, work_node| {
            let rt = &worker;
            rt.ensure_running()?;
            let task = &task_owned;
            let run = run_owned.as_str();
            let tree = workspace.root.as_path();
            let node_key = work_node.node_key.as_deref().unwrap_or_default();

            if work_node.parent_id.is_none() {
                if matches!(node_job, NodeJob::ResumeParent(_)) {
                    rt.store.write(|db| {
                        records::ensure_current(db, task, run)?;
                        dag::transition_state(
                            db,
                            task,
                            Some(run),
                            &work_node.node_id,
                            WorkState::Working,
                            "research_children_complete",
                        )?;
                        Ok(())
                    })?;
                }
                return Ok(());
            }

            let role_id = node_key;
            let nested;
            let (slot, assignment) = if work_node.depth == 1 {
                let Some(Node::Analyst(index)) = Node::parse(node_key) else {
                    anyhow::bail!("Unknown research key {node_key:?}.");
                };
                (Some(index), &task.data["research_frame"]["analysts"][index])
            } else {
                nested = rt.store.read(|db| dag::assignment(db, &work_node))?;
                let assignment = &nested["assignment"];
                validate_reservations(std::slice::from_ref(assignment))?;
                ensure!(
                    assignment["delegation"]["thread_id"] == work_node.node_id
                        && assignment["assignment_generation"] == work_node.generation
                        && nested["epoch"] == workflow::State::load(&task.data)?.epoch,
                    StaleTask(task.id.clone())
                );
                (None, assignment)
            };
            let mut input = assignment_input(
                task,
                &context_owned,
                role_id,
                assignment,
                &work_node.node_id,
            )?;
            let independent = work_node.policy.independent;

            if matches!(node_job, NodeJob::Coordinate(_)) {
                if !independent {
                    Discussion::new(rt, task, run, tree, timeout).coordinate(&input)?;
                }
                return Ok(());
            }
            if !matches!(node_job, NodeJob::Execute(_) | NodeJob::ResumeParent(_)) {
                return Ok(());
            }
            branch::prepare(
                rt,
                task,
                &work_node,
                matches!(node_job, NodeJob::ResumeParent(_)),
                &mut input,
            )?;

            // A crash may follow a committed send but precede the in-memory wake.
            if slot.is_some()
                && !independent
                && coordination::shared(task)
                && !coordination::pending(rt, task, role_id)?.is_empty()
            {
                scheduler::wake_coordinator(work_node.node_id.clone())?;
            }

            let result = saved_contribution(
                rt,
                task,
                run,
                tree,
                "research_analyze",
                research::display_title(assignment),
                &input,
            );
            if result.is_err()
                && rt.store.read(|db| {
                    records::ensure_current(db, task, run)?;
                    let live =
                        dag::ensure_generation(db, &work_node.node_id, work_node.generation)?;
                    Ok(live.work_state == WorkState::Cancelled)
                })?
            {
                // Cancellation revokes the invocation. A late callback belongs
                // to this retired worker, not to its still-running siblings.
                return Ok(());
            }
            if let Err(error) = &result
                && !rt.stopped()
                && !error.is::<crate::pi::PolicyRefusal>()
                && !error.is::<StaleTask>()
            {
                rt.store.write(|db| {
                    records::ensure_current(db, task, run)?;
                    db.event(
                        "research_assignment_failed",
                        json!({
                            "version": version(task)?,
                            "role_id": role_id,
                            "summary": crate::redact(&format!("{error:#}"))
                        }),
                        Some(task),
                        Some(run),
                    )
                })?;
            }
            let contribution = result?;
            if contribution.result["status"] == "delegated" {
                return Ok(());
            }
            rt.store.write(|db| {
                records::ensure_current(db, task, run)?;
                let live = dag::get_node(db, &work_node.node_id)?;
                let submission_id = string(&contribution.result, "submission_id")?;
                ensure!(
                    live.generation == work_node.generation
                        && live.work_state != WorkState::Cancelled
                        && live
                            .result
                            .as_ref()
                            .and_then(|r| r["submission_id"].as_str())
                            == Some(submission_id),
                    StaleTask(task.id.clone())
                );
                if live.work_state != WorkState::Completed {
                    ensure!(
                        contribution.dialogue["lead"]["status"] == "accept",
                        "Research requires lead acceptance before completion."
                    );
                    dag::transition_state(
                        db,
                        task,
                        Some(run),
                        &work_node.node_id,
                        WorkState::Completed,
                        "lead_accepted",
                    )?;
                    crate::workflow::threads::return_submission(db, task, run, submission_id)?;
                }
                Ok(())
            })?;
            let Some(index) = slot else {
                return Ok(());
            };
            let mut st = state_w.lock().unwrap_or_else(|e| e.into_inner());
            st.0[index] = json!(contribution);
            st.1.push((index, contribution));
            Ok(())
        },
    );

    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    ideas.clone_from_slice(&st.0);
    let mut results = std::mem::take(&mut st.1);
    drop(st);
    let summary = schedule_res?;
    if let Some(err) = summary.first_error {
        return Err(err);
    }
    results.sort_by_key(|&(index, _)| index);
    Ok(results)
}

// Validate the exact generation at commit time. A cancellation can arrive
// after the scheduler captured its frame, while other branches keep working.
fn settled_count(db: &crate::store::Db<'_>, task: &Task, data: &mut Value) -> Result<usize> {
    use super::{dag, model::WorkState};
    let mut count = 0;
    let ideas = data["research_ideas"]
        .as_array()
        .context("Missing research results.")?;
    let mut cancelled = Vec::new();
    for (index, assignment) in crate::array_items(&data["research_frame"]["analysts"]).enumerate() {
        let idea = ideas.get(index).context("Missing research slot.")?;
        let node = dag::find_research_node(db, task, &Node::Analyst(index).key())?
            .context("Missing scheduled researcher.")?;
        ensure!(
            assignment["assignment_generation"] == node.generation,
            StaleTask(task.id.clone())
        );
        if node.work_state == WorkState::Cancelled {
            ensure!(idea.is_null(), StaleTask(task.id.clone()));
            cancelled.push(index);
            continue;
        }
        ensure!(
            assignment["cancelled"] != true
                && node.work_state == WorkState::Completed
                && idea["result"]["submission_id"].is_string()
                && node
                    .result
                    .as_ref()
                    .is_some_and(|r| r["submission_id"] == idea["result"]["submission_id"]),
            StaleTask(task.id.clone())
        );

        count += 1;
    }
    for index in cancelled {
        data["research_frame"]["analysts"][index]["cancelled"] = json!(true);
    }
    Ok(count)
}

// A result receipt enters the addressed session as a locator, never as
// inherited narrative. Only loop_prompt_sent records actual delivery.
fn result_locators(rt: &Runtime, task: &Task, recipient: &str, context: &mut Value) -> Result<()> {
    let rows = rt
        .store
        .read(|db| crate::workflow::threads::result_locators(db, task, recipient))?;
    if !rows.is_empty() {
        context["untrusted_findings"] = Value::Array(rows);
    }
    Ok(())
}

pub(crate) fn add_reports(rt: &Runtime, task: &Task, context: &mut Value) -> Result<()> {
    if task.mode.is_development() {
        result_locators(rt, task, "research_lead", context)?;
    }
    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let directory = rt
        .store
        .read(|db| super::submissions::status_view(db, &scope))?;
    context["untrusted_submission_directory"] = json!(directory);
    context["untrusted_ideas"] = task.data["research_ideas"].clone();
    context["untrusted_supplements"] = task.data["research_supplements"].clone();
    context["untrusted_framing"] = task.data["research_frame"].clone();
    let schema = &context["delegation_role_schema"];
    context["available_analysts"] = json!(
        crate::interaction::available_nodes(task)
            .into_iter()
            .map(Node::key)
            .filter(
                |key| super::delegation::target_role(context, &json!(key)).is_some_and(|role| {
                    role.is_empty()
                        || schema["enum"]
                            .as_array()
                            .is_some_and(|roles| roles.iter().any(|r| r == role))
                })
            )
            .collect::<Vec<_>>()
    );
    Ok(())
}

fn validate_reservations(analysts: &[Value]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for job in analysts {
        let receipt = &job["delegation"];
        let thread = string(receipt, "thread_id")?;
        ensure!(
            receipt["task_id"] == thread
                && thread.strip_prefix("n_").is_some_and(crate::valid_id)
                && seen.insert(thread),
            "Expected a unique staged research delegation."
        );
    }
    Ok(())
}

pub(crate) fn register(
    db: &crate::store::Db<'_>,
    task: &Task,
    data: &mut Value,
    mut frame: Value,
) -> Result<()> {
    let mut context = json!({});
    super::delegation::configure_workflow(task, &mut context)?;
    research::validate(&frame, &context)?;
    if let Some(jobs) = frame["analysts"].as_array_mut() {
        for job in jobs {
            super::delegation::qualify_messages(db, task, None, job)?;
        }
    }
    let summary = string(&frame, "summary")?;
    let mut seen = std::collections::HashSet::new();
    let analysts = frame["analysts"]
        .as_array()
        .context("Missing research assignments.")?;
    validate_reservations(analysts)?;
    for job in analysts {
        let key = research::assignment_key(job);
        ensure!(
            seen.insert(key.clone()),
            "Duplicate research question. Give a distinct reason or perspective for another judgment."
        );
        if crate::array_items(&task.data.get("research_frame").unwrap_or(&Value::Null)["analysts"])
            .enumerate()
            .any(|(index, prior)| {
                research::assignment_key(prior) == key
                    && task.data.get("research_ideas").is_some_and(|results| {
                        results[index]["result"]["submission_id"].is_string()
                    })
            })
        {
            anyhow::bail!(
                "A completed report already answers this question. Reuse the report or state what changed."
            );
        }
    }

    data["research_outline"] = crate::patch(
        data.get("research_outline").unwrap_or(&Value::Null),
        json!({"status":"frame","summary":summary}),
    );
    data["research_outline"]["scale"] = scale(&frame)?;
    // Reusing a role number must not replay an earlier assignment's report.
    for (index, job) in frame["analysts"]
        .as_array_mut()
        .context("Missing assignments.")?
        .iter_mut()
        .enumerate()
    {
        let previous = super::dag::find_research_node(db, task, &Node::Analyst(index).key())?;
        job["assignment_generation"] = json!(previous.map_or(0, |n| n.generation + 1));
    }

    data["research_ideas"] = Value::Null;
    // Slot numbers restart in each batch. Earlier supplements remain
    // available to the lead through the committed submission directory.
    data["research_supplements"] = Value::Null;
    data["research_frame"] = frame;
    let mut wf = workflow::State::load(data)?;
    wf.step = workflow::Step::Analyze;
    wf.store_into(data);
    let jobs = data["research_frame"]["analysts"]
        .as_array()
        .context("Missing workflow assignments.")?;
    let scheduled = Task {
        data: data.clone(),
        ..task.clone()
    };
    super::dag::sync_research_plan(db, &scheduled, None, jobs, &[], false)?;
    Ok(())
}

pub(crate) fn run(
    rt: &Runtime,
    task: &Task,
    run: &str,
    tree: Workspace,
    context: &Value,
) -> Result<Task> {
    let mut data = task.data.clone();
    let analysts = data["research_frame"]["analysts"]
        .as_array()
        .filter(|a| !a.is_empty())
        .context("Missing research assignments.")?
        .clone();
    let mut saved = json!({});
    super::delegation::configure_workflow(task, &mut saved)?;
    research::validate(&data["research_frame"], &saved)?;
    validate_reservations(&analysts)?;
    let mut ideas = vec![Value::Null; analysts.len()];
    let results = research(rt, task, run, tree, context, &analysts, &mut ideas)?;
    data["research_ideas"] = Value::Array(ideas);
    rt.guard()?;
    data["research_base"] = context["base"].clone();
    data["action_error"] = Value::Null;
    let contributions: Vec<_> = results.into_iter().map(|(_, result)| result).collect();
    data["research_summary"] = json!(
        contributions
            .iter()
            .map(|r| string(&r.result, "summary"))
            .collect::<Result<Vec<_>>>()?
            .join("\n\n")
    );
    let mut wf = workflow::State::load(&data)?;
    wf.step = workflow::Step::Synthesize;
    wf.store_into(&mut data);
    let event = json!({"step":"analyze","version":version(task)?,"base":context["base"],
        "summary":data["research_summary"],"results":contributions});
    rt.store.update(&task.id, |db| {
        records::ensure_current(db, task, run)?;
        if let Some(split) = implementation::start(db, task, run, &rt.settings.policy)? {
            return Ok(split);
        }
        let count = settled_count(db, task, &mut data)?;
        let scale = &mut data["research_outline"]["scale"];
        scale["analysts"] = json!(count);
        if scale["mode"] != "independent" {
            scale["mode"] = json!(if count > 1 { "standard" } else { "compact" });
        }
        db.transition(task, &task.phase, "work_step", data, event, Some(run), 0)
    })
}

// Each delegation has a stable identity, even when two researchers receive the
// same brief. Isolation is chosen per assignment: the team shares nothing only
// when every researcher was dispatched as independent.
fn scale(plan: &Value) -> Result<Value> {
    let analysts = plan["analysts"]
        .as_array()
        .context("Missing research plan.")?;
    ensure!(!analysts.is_empty(), "Missing research assignments.");
    let mode = if analysts.iter().all(|job| job["independent"] == true) {
        "independent"
    } else if analysts.len() == 1 {
        "compact"
    } else {
        "standard"
    };
    Ok(json!({"mode":mode,"analysts":analysts.len(),"merged":0}))
}

fn follow_up_input(
    task: &Task,
    context: &Value,
    index: usize,
    node_id: &str,
    parent_id: &str,
) -> Result<Value> {
    let probe = &task.data["research_probe"];
    let question = string(probe, "question")?;
    let mut input = research_input(task, context, index, node_id)?;
    input["scheduler_purpose"] = json!("research.followup");
    // Retries must reuse the persisted assignment key until a supplement commits.
    let key = research::probe_key(question);
    let prior = crate::array_items(&task.data["research_supplements"])
        .filter(|entry| {
            entry["target"] == input["role_id"]
                && entry["question"]
                    .as_str()
                    .is_some_and(|q| research::probe_key(q) == key)
        })
        .count();
    input["assignment_key"] = json!(if prior == 0 {
        format!("probe_{key}")
    } else {
        format!("probe:{prior}:{key}")
    });
    input["parent_submission_id"] = json!(parent_id);
    input["untrusted_probe"] = json!({"question":question});
    input["allowed_record_ids"] = json!([parent_id]);
    Ok(input)
}

#[test]
fn mixed_team_context_is_scoped_on_initial_dispatch_and_follow_up() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let mut task = store.write(|db| {
        db.add_fixture(
            &crate::brainstorming::spec_from_text("Compare choices")?,
            Value::Null,
            crate::store::TaskMode::Brainstorming,
        )
    })?;
    let frame = json!({"analysts":[
        {"title":"A","detail":"Check A","role":"critic"},
        {"title":"B","detail":"Check B","role":"researcher","independent":true,"assignment_generation":2}
    ]});
    assert_eq!(scale(&frame)?["mode"], "standard");
    task.data["research_frame"] = frame.clone();
    task.data["operator_guidance"] = json!([{"text":"Use current data","reference":"private conversation","summary":"private reply"}]);
    task.data["research_probe"] = json!({"question":"Check again","summary":"private summary"});
    task.data["research_ideas"] = json!([{"result":{"notes":"Evidence"},"dialogue":"private history"},{"result":{"notes":"private notes"}}]);
    let context = json!({
        "base":"base","version":1,"brainstorm_plan":{"checklist":"Review costs"},
        "untrusted_candidate_documents":[{"path":"draft.md","text":"Draft"}],
        "project_root":"/project","untrusted_lead_history":"private history","untrusted_framing":frame
    });
    let probe = follow_up_input(&task, &context, 0, "node", "original")?;
    assert_eq!(probe["allowed_record_ids"], json!(["original"]));
    assert!(probe.get("untrusted_prior_analysis").is_none());
    assert_eq!(probe["assignment_key"], "probe_Check again");
    task.data["research_supplements"] = json!([
        {"target":"analyst-1","question":"Check again"},
        {"target":"analyst-0","question":"Other question"}
    ]);
    let retry = follow_up_input(&task, &context, 0, "node", "original")?;
    assert_eq!(retry["assignment_key"], probe["assignment_key"]);
    task.data["research_supplements"] = json!([{"target":"analyst-0","question":"Check again"}]);
    let repeated = follow_up_input(&task, &context, 0, "node", "original")?;
    assert_eq!(repeated["assignment_key"], "probe:1:Check again");
    assert!(!probe.to_string().contains("private"));
    for index in [0, 1] {
        let input = research_input(&task, &context, index, "node")?;
        assert_eq!(
            input["assignment"]["independent"],
            frame["analysts"][index]["independent"]
        );
        assert!(input.get("spec").is_none());
        assert!(input.get("allowed_record_ids").is_none());
        assert_eq!(
            input["assignment"]["detail"],
            frame["analysts"][index]["detail"]
        );
        assert_eq!(
            input["assignment"]["assignment_generation"],
            frame["analysts"][index]["assignment_generation"]
        );
        let probe = follow_up_input(&task, &context, index, "node", "original")?;
        assert_eq!(probe["allowed_record_ids"], json!(["original"]));
        assert_eq!(probe["untrusted_probe"], json!({"question":"Check again"}));
        for turn in [input, probe] {
            assert_eq!(turn["role_model"], frame["analysts"][index]["role"]);
            assert_eq!(turn["workflow_role"], frame["analysts"][index]["role"]);
            assert!(!turn.to_string().contains("private"));
            for key in [
                "operator_guidance",
                "brainstorm_plan",
                "project_root",
                "untrusted_candidate_documents",
                "untrusted_prior_analysis",
            ] {
                assert!(turn.get(key).is_none(), "{key}");
            }
        }
    }
    Ok(())
}

pub(crate) fn probe_source(
    db: &crate::store::Db<'_>,
    task: &Task,
    role_id: &str,
) -> Result<(usize, String, String)> {
    let Some(Node::Analyst(index)) = crate::interaction::available_nodes(task)
        .into_iter()
        .find(|node| node.key() == role_id)
    else {
        anyhow::bail!("The requested analysis target is unavailable.");
    };
    let assignment = &task.data["research_frame"]["analysts"][index];

    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let node = super::dag::find_research_node(db, task, role_id)?
        .context("Follow-up requires a research node.")?;
    ensure!(
        assignment["assignment_generation"] == node.generation
            && assignment["delegation"]["thread_id"] == node.node_id
            && assignment["delegation"]["task_id"] == node.node_id,
        "Stale follow-up assignment."
    );
    let parent = super::submissions::original_report(db, task, &scope, &node)?;
    Ok((index, node.node_id, parent.id))
}

pub(crate) fn follow_up(
    rt: &Runtime,
    task: &Task,
    run: &str,
    tree: &std::path::Path,
    context: &Value,
) -> Result<Task> {
    let probe = &task.data["research_probe"];
    let role_id = string(probe, "target")?;
    let (index, node_id, parent_sub_id) = rt.store.read(|db| {
        records::ensure_current(db, task, run)?;
        probe_source(db, task, role_id)
    })?;
    let assignment = &task.data["research_frame"]["analysts"][index];
    let input = follow_up_input(task, context, index, &node_id, &parent_sub_id)?;
    let result = saved_contribution(
        rt,
        task,
        run,
        tree,
        "research_analyze",
        research::display_title(assignment),
        &input,
    )?;
    rt.guard()?;
    rt.store.update(&task.id, |db| {
        records::ensure_current(db, task, run)?;
        let mut followups = task.data["research_supplements"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut supplement = json!({"target":role_id,"question":probe["question"],"result":result});
        if task.mode == crate::store::TaskMode::Brainstorming {
            supplement["probe_inputs"] = json!(crate::brainstorming::probe_inputs(
                db,
                task,
                string(context, "base")?,
            )?);
        }
        followups.push(supplement);
        db.transition(
            task,
            &task.phase,
            "work_step",
            patch(
                &task.data,
                json!({"research_probe":null,"research_supplements":followups,"action_error":null}),
            ),
            json!({"step":"probe","version":version(task)?,"role_id":role_id,"result":result}),
            Some(run),
            0,
        )
    })
}
