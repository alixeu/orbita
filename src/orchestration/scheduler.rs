//! Arbitrary-depth tree scheduler backed by SQLite `work_nodes` + host permit pool.
//! Supports recursive `(node_id, NodeWork)` scheduling with slot-yielding (`Park`/`Ready`),
//! bounded resident threads (`width * 2`), `retired` cancellation fencing, and watchdog SIGKILL.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

use super::dag::{
    children_awaiting_review, parents_ready_to_resume, plan_version, ready_nodes, transition_state,
};
use super::model::{WorkNode, WorkState};
use crate::process::{Deadline, monitor::Monitor};
use crate::store::{StaleTask, Store, Task};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeJob {
    /// Execute a ready `pending` node (leaf or intermediate coordinator).
    Execute(String),
    /// Wake a parent node to review one or more `result_available` children.
    ReviewChild { parent_id: String, child_id: String },
    /// Wake a `waiting_for_children` parent whose active children are all `completed`.
    ResumeParent(String),
    /// Wake a parent or LCA to handle async coordination / escalation messages.
    Coordinate(String),
}

impl NodeJob {
    pub fn node_id(&self) -> &str {
        match self {
            Self::Execute(id) | Self::ResumeParent(id) | Self::Coordinate(id) => id,
            Self::ReviewChild { parent_id, .. } => parent_id,
        }
    }
}

enum Event {
    Park(NodeJob),
    Ready(NodeJob, mpsc::Sender<()>),
    Coordinate(String),
    Done(NodeJob, Result<()>),
}

thread_local! {
    static WORKER: std::cell::OnceCell<(NodeJob, mpsc::Sender<Event>)> = const { std::cell::OnceCell::new() };
}

pub fn watchdog_timeout(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        Duration::MAX
    } else {
        timeout.saturating_add(Duration::from_secs(2))
    }
}

pub struct Wait(Option<(NodeJob, mpsc::Sender<Event>)>);

/// Release the current worker's host concurrency permit while blocked on a parent lock
/// or synchronous helper.
pub fn suspend() -> Result<Wait> {
    let worker = WORKER.with(|slot| slot.get().cloned());
    if let Some((job, send)) = &worker {
        send.send(Event::Park(job.clone()))
            .map_err(|_| anyhow::anyhow!("Tree scheduler stopped."))?;
    }
    Ok(Wait(worker))
}

impl Wait {
    pub(crate) fn resume(self, deadline: &Deadline<'_>) -> Result<()> {
        let Some((job, send)) = self.0 else {
            return Ok(());
        };
        let (wake, receive) = mpsc::channel();
        send.send(Event::Ready(job, wake))
            .map_err(|_| anyhow::anyhow!("Tree scheduler stopped."))?;
        loop {
            let remaining = deadline.remaining()?;
            crate::process::monitor::progress();
            match receive.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(()) => return deadline.check_stop(),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}

pub fn wake_coordinator(target_node_id: String) -> Result<()> {
    WORKER.with(|slot| {
        if let Some((_, send)) = slot.get() {
            send.send(Event::Coordinate(target_node_id))
                .map_err(|_| anyhow::anyhow!("Tree scheduler stopped."))?;
        }
        Ok(())
    })
}

pub struct Watch<'a> {
    pub stop: &'a AtomicBool,
    pub cancel: Arc<AtomicBool>,
    pub timeout: Duration,
    pub idle: Duration,
    pub grace: Duration,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Debug, Default)]
pub struct ScheduleSummary {
    pub completed_jobs: usize,
    pub failed_nodes: Vec<(String, String)>,
    pub first_error: Option<anyhow::Error>,
}

/// Drive an arbitrary-depth `work_nodes` tree in `store` until all reachable nodes finish
/// (or stop/timeout/budget halts scheduling).
#[allow(clippy::too_many_arguments)]
pub fn schedule<P: Send + 'static>(
    store: &Store,
    task: &Task,
    run_id: Option<&str>,
    width: usize,
    first_permit: Option<P>,
    mut acquire_extra: impl FnMut() -> Result<Option<P>>,
    watch: Watch<'_>,
    work: impl Fn(NodeJob, WorkNode) -> Result<()> + Send + Sync + 'static,
) -> Result<ScheduleSummary> {
    crate::workflow::task_definition(task)?;
    let plan_ver = plan_version(task);
    let (send, receive) = mpsc::channel();
    let mut active: HashMap<NodeJob, Monitor> = HashMap::new();
    let mut coordination: VecDeque<String> = VecDeque::new();
    let mut failed_coord: HashSet<String> = HashSet::new();
    let mut parked: HashSet<NodeJob> = HashSet::new();
    let mut resume: VecDeque<(NodeJob, mpsc::Sender<()>)> = VecDeque::new();
    let mut failures: Vec<(String, anyhow::Error)> = Vec::new();
    let mut completed_jobs = 0usize;
    let mut policy_err: Option<anyhow::Error> = None;
    let mut stop_err: Option<anyhow::Error> = None;
    let mut budget_err: Option<anyhow::Error> = None;
    let mut cancelled_at: Option<Instant> = None;

    let width = width.max(1);
    let resident_limit = width.saturating_mul(2);
    let permits = Arc::new(std::sync::Mutex::new(vec![first_permit]));
    let work = Arc::new(work);
    let mut retry_at = Some(Instant::now());

    loop {
        let now = Instant::now();
        if watch.stop.load(Ordering::Acquire) || watch.cancel.load(Ordering::Acquire) {
            stop_err.get_or_insert_with(|| anyhow::anyhow!("Orchestration interrupted."));
        }
        if let Some((job, _)) = active
            .iter()
            .find(|(_, mon)| mon.expired(watch.timeout, watch.idle))
        {
            stop_err.get_or_insert_with(|| {
                anyhow::anyhow!("Orchestration watchdog timed out on {job:?}.")
            });
        }
        if stop_err.is_some() {
            watch.cancel.store(true, Ordering::Release);
            if now.duration_since(*cancelled_at.get_or_insert(now)) >= watch.grace {
                for mon in active.values() {
                    mon.cancel();
                }
                break;
            }
        }

        while stop_err.is_none()
            && active.len() - parked.len() < width
            && !watch.stop.load(Ordering::Acquire)
            && !watch.cancel.load(Ordering::Acquire)
            && retry_at.is_some_and(|at| now >= at)
        {
            // Resume parked workers first, but keep them queued until admission succeeds.
            let fresh = if resume.is_empty() {
                if budget_err.is_some() || active.len() >= resident_limit {
                    retry_at = None;
                    break;
                }
                let Some(next) = pick_next_job(
                    store,
                    task,
                    plan_ver,
                    &active,
                    &failed_coord,
                    &mut coordination,
                )?
                else {
                    retry_at = None;
                    break;
                };
                Some(next)
            } else {
                None
            };

            let needs_permit = permits.lock().unwrap().len() == active.len() - parked.len();
            if needs_permit {
                match acquire_extra() {
                    Ok(Some(lease)) => permits.lock().unwrap().push(Some(lease)),
                    Ok(None) => {
                        retry_at = Some(now + Duration::from_millis(250));
                        break;
                    }
                    Err(err) => {
                        stop_err = Some(err);
                        break;
                    }
                }
            }

            let Some((job, node)) = fresh else {
                let (job, wake) = resume.pop_front().expect("queued resume");
                parked.remove(&job);
                let _ = wake.send(());
                continue;
            };
            // Selecting work and acquiring a permit can race cancellation, a plan
            // update or reassignment. Recheck eligibility in the same IMMEDIATE
            // transaction that claims the node, before launching any worker.
            let claimed = store.write(|db| {
                if let Some(run) = run_id {
                    ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
                }
                let eligible = match &job {
                    NodeJob::Coordinate(_) | NodeJob::ReviewChild { .. } => {
                        let current = super::dag::get_node(db, &node.node_id)?;
                        if current.generation != node.generation
                            || current.work_state == WorkState::Cancelled
                        {
                            return Ok(None);
                        }
                        if let NodeJob::ReviewChild { child_id, .. } = &job {
                            let child = super::dag::get_node(db, child_id)?;
                            if current.work_state.is_terminal()
                                || child.parent_id.as_deref() != Some(current.node_id.as_str())
                                || child.work_state != WorkState::ResultAvailable
                            {
                                return Ok(None);
                            }
                        }
                        return Ok(Some(current));
                    }
                    NodeJob::Execute(_) => ready_nodes(db, &task.id, task.revision, plan_ver)?,
                    NodeJob::ResumeParent(_) => {
                        parents_ready_to_resume(db, &task.id, task.revision, plan_ver)?
                    }
                };
                // Compare the full selection, including generation, original state
                // and active_run_id, as well as the refreshed dependency checks.
                if !eligible.contains(&node) {
                    return Ok(None);
                }
                transition_state(
                    db,
                    task,
                    run_id,
                    &node.node_id,
                    WorkState::Working,
                    "scheduled",
                )
                .map(Some)
            });
            let claimed = match claimed {
                Ok(node) => node,
                Err(err) => {
                    stop_err = Some(err);
                    break;
                }
            };
            if let NodeJob::Coordinate(id) = &job {
                coordination.retain(|queued| queued != id);
            }
            let Some(node) = claimed else {
                if needs_permit {
                    permits.lock().unwrap().pop();
                }
                continue;
            };
            let leases = permits.clone();
            let work = work.clone();
            let send = send.clone();
            let monitor = Monitor::new();
            active.insert(job.clone(), monitor.clone());
            std::thread::Builder::new()
                .name(format!("orch-{}", node.display_id()))
                .spawn(move || {
                    monitor.attach();
                    WORKER.with(|slot| {
                        let _ = slot.set((job.clone(), send.clone()));
                    });
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        work(job.clone(), node)
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Orchestration worker panicked.")));
                    drop(work);
                    drop(leases);
                    let _ = send.send(Event::Done(job, result));
                })
                .context("Failed to spawn orchestration worker thread.")?;
        }

        if active.is_empty() && (retry_at.is_none() || stop_err.is_some() || budget_err.is_some()) {
            break;
        }

        let (job, result) = match receive.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Park(job)) => {
                ensure!(parked.insert(job), "Worker already parked.");
                permits.lock().unwrap().pop();
                retry_at = Some(Instant::now());
                continue;
            }
            Ok(Event::Ready(job, wake)) => {
                ensure!(parked.contains(&job), "Worker not parked.");
                resume.push_back((job, wake));
                retry_at = Some(Instant::now());
                continue;
            }
            Ok(Event::Coordinate(target_id)) => {
                if !coordination.contains(&target_id) {
                    coordination.push_back(target_id);
                }
                retry_at = Some(Instant::now());
                continue;
            }
            Ok(Event::Done(job, res)) => (job, res),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(err) => return Err(err.into()),
        };

        let mon = active.remove(&job).expect("one Done per active job");
        if parked.remove(&job) {
            resume.retain(|(k, _)| k != &job);
        } else if !active.is_empty() {
            permits.lock().unwrap().pop();
        }
        retry_at = Some(Instant::now());

        if mon.expired(watch.timeout, watch.idle) {
            stop_err.get_or_insert_with(|| {
                anyhow::anyhow!("Orchestration watchdog timed out on {job:?}.")
            });
        }
        if stop_err.is_some() {
            continue;
        }
        match result {
            Ok(()) => {
                completed_jobs += 1;
                if let NodeJob::Coordinate(id) = &job {
                    failed_coord.remove(id);
                }
            }
            Err(err) if err.is::<crate::pi::PolicyRefusal>() => {
                let id = job.node_id().to_owned();
                if !matches!(job, NodeJob::Coordinate(_)) {
                    let _ = store.write(|db| {
                        transition_state(db, task, run_id, &id, WorkState::Failed, "policy_refusal")
                    });
                }
                policy_err.get_or_insert(err);
            }
            Err(err) if err.is::<StaleTask>() => {
                stop_err.get_or_insert(err);
            }
            Err(err) if err.is::<crate::usage::TaskBudgetReached>() => {
                budget_err.get_or_insert(err);
            }
            Err(err) => {
                let id = job.node_id().to_owned();
                if matches!(job, NodeJob::Coordinate(_)) {
                    failed_coord.insert(id.clone());
                } else {
                    let _ = store.write(|db| {
                        transition_state(db, task, run_id, &id, WorkState::Failed, "worker_failed")
                    });
                }
                failures.push((id, err));
            }
        }
    }

    if let Some(err) = policy_err.or(stop_err).or(budget_err) {
        return Err(err);
    }
    let failed_nodes: Vec<(String, String)> = failures
        .iter()
        .map(|(id, err)| (id.clone(), format!("{err:#}")))
        .collect();
    let first_error = failures
        .into_iter()
        .min_by_key(|(_, err)| !err.is::<crate::pi::AgentBlocked>())
        .map(|(_, err)| err);
    Ok(ScheduleSummary {
        completed_jobs,
        failed_nodes,
        first_error,
    })
}

#[allow(clippy::too_many_arguments)]
fn pick_next_job(
    store: &Store,
    task: &Task,
    plan_ver: i64,
    active: &HashMap<NodeJob, Monitor>,
    failed_coord: &HashSet<String>,
    coordination: &mut VecDeque<String>,
) -> Result<Option<(NodeJob, WorkNode)>> {
    let is_active_non_coord = |id: &str| {
        active
            .keys()
            .any(|j| !matches!(j, NodeJob::Coordinate(_)) && j.node_id() == id)
    };
    let is_active_coord = |id: &str| active.contains_key(&NodeJob::Coordinate(id.to_owned()));

    store.read(|db| {
        while let Some(pos) = coordination.iter().position(|id| !is_active_coord(id)) {
            let id = &coordination[pos];
            let node = super::dag::get_node(db, id)?;
            if node.root_task_id == task.id
                && node.task_revision == task.revision
                && node.plan_version == plan_ver
                && node.work_state != WorkState::Cancelled
            {
                return Ok(Some((NodeJob::Coordinate(id.clone()), node)));
            }
            coordination.remove(pos);
        }
        for child in children_awaiting_review(db, &task.id, task.revision, plan_ver)? {
            if let Some(parent_id) = &child.parent_id
                && !is_active_non_coord(parent_id)
            {
                let parent = super::dag::get_node(db, parent_id)?;
                if !parent.work_state.is_terminal() {
                    return Ok(Some((
                        NodeJob::ReviewChild {
                            parent_id: parent_id.clone(),
                            child_id: child.node_id,
                        },
                        parent,
                    )));
                }
            }
        }
        let ready: Vec<WorkNode> = ready_nodes(db, &task.id, task.revision, plan_ver)?
            .into_iter()
            .filter(|n| !is_active_non_coord(&n.node_id))
            .collect();
        if let Some(chosen) = ready.into_iter().next() {
            let id = chosen.node_id.clone();
            return Ok(Some((NodeJob::Execute(id), chosen)));
        }
        for parent in parents_ready_to_resume(db, &task.id, task.revision, plan_ver)? {
            if is_active_non_coord(&parent.node_id) {
                continue;
            }
            let busy = |id: &String| {
                coordination.contains(id) || is_active_coord(id) || failed_coord.contains(id)
            };
            let blocked_by_coord = busy(&parent.node_id)
                || super::dag::direct_children(db, &parent.node_id)?
                    .iter()
                    .any(|d| busy(&d.node_id));
            if blocked_by_coord {
                continue;
            }
            let id = parent.node_id.clone();
            return Ok(Some((NodeJob::ResumeParent(id), parent)));
        }
        Ok(None)
    })
}
