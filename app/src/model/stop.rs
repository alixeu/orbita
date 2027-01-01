use super::*;

#[derive(Clone, PartialEq)]
pub(crate) struct Target {
    pub repo: PathBuf,
    pub id: String,
    revision: i64,
    is_subtask: bool,
}

impl Target {
    pub(super) fn matches(&self, repo: &Path, run: &Run) -> bool {
        self.repo == repo
            && self.id == run.id
            && self.revision == run.context.revision
            && self.is_subtask == run.context.is_subtask
    }

    pub(super) fn same_task(&self, repo: &Path, run: &Run) -> bool {
        self.repo == repo && self.id == run.id
    }

    fn same_project_task(&self, other: &Self) -> bool {
        self.repo == other.repo && self.id == other.id
    }
}

pub(super) struct Pending {
    target: Target,
    reply: Receiver<(Result<Value>, Result<Run>)>,
}

fn stop_notice(receipt: &Value) -> Result<String> {
    ensure!(
        receipt["status"] == "cancelled",
        "停止未完整确认，请检查运行记录。"
    );
    let workers = receipt["unconfirmed"]
        .as_array()
        .context("取消已提交，但缺少执行进程退出回执。请检查运行记录。")?;
    if !workers.is_empty() {
        let ids = workers
            .iter()
            .map(|id| {
                id.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| id.to_string())
            })
            .collect::<Vec<_>>()
            .join("、");
        anyhow::bail!(
            "部分停止 · 已取消后续调度，以下 {} 个执行实例尚未确认退出。\n{}",
            workers.len(),
            ids
        );
    }
    Ok(format!(
        "当前运行已停止 · {} 个任务 · {} 个角色 · {} 个异步作业",
        receipt["tasks"], receipt["roles"], receipt["jobs"]
    ))
}

struct BackgroundRound {
    receiver: Receiver<Result<Update>>,
    progress: Receiver<Run>,
}

pub(crate) struct Background {
    pub target: Target,
    pub title: String,
    pub status: String,
    job: Option<BackgroundRound>,
    stop: Option<Pending>,
    receipt: Option<String>,
    round_failure: Option<String>,
    terminal: bool,
    refresh_pending: bool,
}

impl Background {
    pub fn active(&self) -> bool {
        self.job.is_some() || self.stop.is_some()
    }

    pub(super) fn matches(&self, target: &Target) -> bool {
        self.target == *target
    }

    fn same_project_task(&self, target: &Target) -> bool {
        self.target.same_project_task(target)
    }

    fn settled(&self) -> bool {
        // The scheduler can still be draining work for another root after a stop.
        !self.active() || (self.terminal && self.receipt.is_some())
    }

    pub(super) fn accepts_returned(&self, run: &Run) -> bool {
        self.settled() && (!self.terminal || run.terminal || run.context.read_only)
    }

    pub fn stoppable(&self) -> bool {
        !self.target.is_subtask && self.job.is_some() && !self.terminal && self.stop.is_none()
    }

    fn poll(&mut self) -> Option<Run> {
        let mut snapshot = None;
        if let Some(job) = &self.job {
            let result = job.receiver.try_recv();
            if matches!(result, Err(TryRecvError::Empty)) {
                snapshot = job.progress.try_recv().ok();
            } else {
                self.job = None;
                match result.context("后台执行中断").and_then(|r| r) {
                    Ok(Update::Run(run) | Update::Refreshed(run, None)) => snapshot = Some(*run),
                    Ok(Update::Refreshed(run, Some(error))) => {
                        self.round_failure = Some(format!("项目轮次失败 · {error:#}"));
                        snapshot = Some(*run);
                    }
                    Err(error) => self.round_failure = Some(format!("项目轮次失败 · {error:#}")),
                    _ => self.round_failure = Some("后台返回了意外结果".into()),
                }
            }
        }
        // Even a terminal frame may predate the stop's worker acknowledgements.
        // Only the fresh inspection below can supersede a stop receipt.
        if self.terminal
            && (self.receipt.is_some() || snapshot.as_ref().is_some_and(|r| !r.terminal))
        {
            snapshot = None;
        }
        if let Some(pending) = &self.stop {
            let result = pending.reply.try_recv();
            if !matches!(result, Err(TryRecvError::Empty)) {
                self.stop = None;
                let notice = result
                    .context("停止请求中断")
                    .and_then(|(receipt, current)| {
                        snapshot = current.ok();
                        let receipt = receipt?;
                        self.terminal = true;
                        ensure!(
                            snapshot.as_ref().is_some_and(|r| r.phase == "cancelled"),
                            "请重新打开运行核实停止结果。"
                        );
                        stop_notice(&receipt)
                    });
                self.receipt =
                    Some(notice.unwrap_or_else(|error| format!("停止未确认 · {error:#}")));
            }
        }
        if let Some(run) = &snapshot {
            self.target.revision = run.context.revision;
            self.terminal = run.terminal || run.context.read_only;
            if self.round_failure.is_none() {
                let state = if run.action_failed() {
                    "执行失败"
                } else if self.job.is_some() {
                    "后台运行"
                } else {
                    "本轮结束"
                };
                let status = format!(
                    "{state} · {} · {} 条事件",
                    engine::details::phase_name(&run.phase),
                    run.events.len()
                );
                if run.action_failed() && !self.active() && self.receipt.is_none() {
                    self.round_failure = Some(status);
                } else {
                    self.status = status;
                }
            }
        }
        // A stop receipt covers the selected task, not other work in this round.
        let stop = if self.stop.is_some() {
            Some("停止中 · 正在核实进程退出")
        } else {
            self.receipt.as_deref()
        };
        match (stop, self.round_failure.as_deref()) {
            (Some(stop), Some(error)) => self.status = format!("{stop}\n{error}"),
            (Some(message), None) | (None, Some(message)) => self.status = message.to_owned(),
            (None, None) => {}
        }
        snapshot
    }
}

pub(super) fn can_replace(current: &Run, run: &Run) -> bool {
    // A full page of hidden trace rows still advances the raw journal cursor.
    let watermark = |snapshot: &Run| {
        snapshot
            .events
            .last()
            .map(|event| event.id)
            .or(snapshot.older_events)
    };
    (!current.terminal || run.terminal)
        && (current.phase != "cancelled" || run.phase == "cancelled")
        && (!current.context.read_only || run.context.read_only)
        && watermark(current) <= watermark(run)
}

fn load_return_anchor(
    repo: &Path,
    id: &str,
    run: &mut Run,
    revision: i64,
    event: i64,
) -> Result<()> {
    let mut before = run
        .older_events
        .context("找不到返回位置，请刷新运行记录。")?;
    let mut page = engine::timeline::older_events(repo, id, before)?;
    let mut newer = Vec::new();
    while !page
        .events
        .iter()
        .any(|item| item.id == event && item.revision == revision)
    {
        before = page
            .older
            .filter(|&next| next < before && next > event)
            .context("找不到返回位置，请刷新运行记录。")?;
        newer.push(page.events);
        page = engine::timeline::older_events(repo, id, before)?;
    }
    page.events.extend(newer.into_iter().rev().flatten());
    page.events.append(&mut run.events);
    engine::timeline::pair_intervals(&mut page.events);
    run.events = page.events;
    run.older_events = page.older;
    Ok(())
}

impl Model {
    pub(crate) fn close_agent(&mut self) -> Result<()> {
        use super::tracking::Document;
        if let Some(index) = self.viewer().and_then(|viewer| {
            viewer.documents.iter().rev().find_map(|doc| match doc {
                Document::Event(i)
                | Document::Decisions(i)
                | Document::Files(i)
                | Document::File(i, _) => Some(*i),
                _ => None,
            })
        }) {
            self.event = index;
        }
        self.tracking.viewer = None;
        self.page = self.agent_origin;
        self.refresh_returned_run()
    }

    fn pending_return(&self) -> bool {
        self.page == Page::Run
            && self.run.as_ref().is_some_and(|run| {
                self.background.iter().any(|entry| {
                    entry.refresh_pending
                        && entry.settled()
                        && self
                            .library
                            .project()
                            .is_some_and(|repo| entry.target.matches(repo, run))
                })
            })
    }

    fn refresh_returned_run(&mut self) -> Result<()> {
        if self.page != Page::Run || self.job.is_some() || self.workflow_stop.is_some() {
            return Ok(());
        }
        let (Some(run), Some(repo)) = (self.run.as_ref(), self.library.project()) else {
            return Ok(());
        };
        let target = Target {
            repo: repo.to_owned(),
            id: run.id.clone(),
            revision: run.context.revision,
            is_subtask: run.context.is_subtask,
        };
        let Some(background) = self
            .background
            .iter_mut()
            .find(|entry| entry.settled() && entry.same_project_task(&target))
        else {
            return Ok(());
        };
        if !background.matches(&target) {
            self.notice = "任务身份已更改，请重新打开运行。".into();
            return Ok(());
        }
        // Consume once, including on read failure. Explicit reopen can retry.
        background.refresh_pending = false;
        let anchor = run
            .events
            .get(self.event)
            .map(|event| (event.revision, event.id));
        let oldest = self.tracking.loaded_from.or(anchor);
        self.spawn("刷新运行状态", move |repo| {
            let mut run = engine::inspect(repo, &target.id)?;
            if target.matches(repo, &run)
                && let Some((revision, event)) = oldest
                && !run
                    .events
                    .iter()
                    .any(|item| item.id == event && item.revision == revision)
            {
                load_return_anchor(repo, &target.id, &mut run, revision, event)?;
            }
            Ok(Update::ReturnedRun {
                target,
                anchor,
                run: Box::new(run),
            })
        })?;
        Ok(())
    }

    pub fn active_work(&self) -> Option<&'static str> {
        self.busy()
            .or_else(|| self.pending_return().then_some("刷新运行状态"))
            .or_else(|| {
                (!self.finishing_rounds.is_empty()
                    || self.background.iter().any(Background::active))
                .then_some("仍有项目在后台运行")
            })
    }

    pub fn project_running(&self) -> bool {
        self.library.project().is_some_and(|repo| {
            self.finishing_rounds.contains_key(repo)
                || self
                    .background
                    .iter()
                    .any(|b| b.active() && b.target.repo == repo)
        })
    }

    pub fn can_background(&self) -> bool {
        self.can_stop()
            && !self.workflow_stopping()
            && self.round_target().is_some()
            && !self.project_running()
    }

    pub(super) fn retire_round_notice(&mut self) {
        let (Some(repo), Some(run)) = (self.library.project(), self.run.as_ref()) else {
            return;
        };
        self.background.retain(|entry| {
            entry.active()
                || entry.receipt.is_some()
                || entry.round_failure.is_some()
                || !entry.target.matches(repo, run)
        });
    }

    pub fn park_round(&mut self) -> Result<()> {
        ensure!(self.can_background(), "当前轮次已变更。");
        let target = self.round_target().context("请选择运行。")?;
        let Some(Job {
            kind: JobKind::Round(round),
            receiver,
            ..
        }) = self.job.take()
        else {
            unreachable!("can_background requires a running round");
        };
        self.background
            .retain(|b| b.target.repo != target.repo || b.target.id != target.id);
        self.background.push(Background {
            target,
            title: self.run.as_ref().unwrap().title.clone(),
            status: "后台运行".into(),
            job: Some(BackgroundRound {
                receiver,
                progress: round.progress,
            }),
            stop: None,
            receipt: None,
            round_failure: None,
            terminal: false,
            refresh_pending: false,
        });
        Ok(())
    }

    pub fn stop_background(&mut self, target: Target) -> Result<()> {
        let entry = self
            .background
            .iter_mut()
            .find(|b| b.target == target && b.stoppable())
            .context("后台运行已变更，请重新确认。")?;
        entry.stop = Some(Self::request_stop(target)?);
        entry.receipt = None;
        entry.status = "停止中 · 正在核实进程退出".into();
        Ok(())
    }

    pub(crate) fn poll_background(&mut self) -> Result<bool> {
        let mut changed = false;
        // Discard the pre-stop snapshot, but surface failures of the project round.
        if let Some((repo, reply)) =
            self.finishing_rounds
                .iter()
                .find_map(|(repo, receiver)| match receiver.try_recv() {
                    Err(TryRecvError::Empty) => None,
                    reply => Some((repo.clone(), reply)),
                })
        {
            self.finishing_rounds.remove(&repo);
            reply
                .context("后台执行中断")?
                .and_then(|update| match update {
                    Update::Refreshed(_, Some(error)) => Err(error),
                    _ => Ok(()),
                })
                .with_context(|| format!("项目轮次失败 · {}", repo.display()))?;
            changed = true;
        }
        for entry in self.background.iter_mut().filter(|b| b.active()) {
            let stoppable = entry.stoppable();
            let status = entry.status.clone();
            let settled = entry.settled();
            let snapshot = entry.poll();
            changed |= !entry.active() || stoppable != entry.stoppable() || status != entry.status;
            // A final reply can arrive behind a foreground read or while another
            // page owns the event indices. Reinspect once that run is visible.
            if !settled && entry.settled() {
                entry.refresh_pending = true;
            }
            if let Some(mut run) = snapshot
                && self.page == Page::Run
                && self.job.is_none()
                && self.workflow_stop.is_none()
                && let Some(repo) = self.library.project()
                && entry.target.matches(repo, &run)
                && let Some(old) = self
                    .run
                    .as_ref()
                    .filter(|old| entry.target.matches(repo, old))
                && can_replace(old, &run)
            {
                entry.refresh_pending = false;
                if old != &run {
                    let anchor = old
                        .events
                        .get(self.event)
                        .filter(|_| self.event + 1 < old.events.len());
                    // Following the newest event is independent of how far back
                    // the operator has paged through history.
                    if let Some((_, first)) = self
                        .tracking
                        .loaded_from
                        .or_else(|| anchor.map(|e| (e.revision, e.id)))
                        && let Some(before) = run.older_events
                        && first < before
                    {
                        // Keep previously loaded history only where the pages overlap.
                        // A gap requires the normal paged read on return.
                        if old.events.last().is_none_or(|last| last.id < before) {
                            entry.refresh_pending = true;
                            continue;
                        }
                        let prefix = old.events.iter().take_while(|e| e.id < before);
                        run.events.splice(..0, prefix.cloned());
                        run.older_events = old.older_events;
                        engine::timeline::pair_intervals(&mut run.events);
                        if old == &run {
                            continue;
                        }
                    }
                    self.event = anchor
                        .and_then(|anchor| {
                            run.events.iter().position(|event| {
                                event.id == anchor.id && event.revision == anchor.revision
                            })
                        })
                        .unwrap_or_else(|| run.events.len().saturating_sub(1));
                    self.run = Some(run);
                    changed = true;
                }
            }
        }
        if self.pending_return() && self.job.is_none() && self.workflow_stop.is_none() {
            self.refresh_returned_run()?;
            changed = true;
        }
        Ok(changed)
    }

    pub(crate) fn workflow_stopping(&self) -> bool {
        self.workflow_stop.is_some()
    }

    pub(crate) fn stop_target(&self) -> Option<Target> {
        self.round_target().filter(|target| !target.is_subtask)
    }

    fn round_target(&self) -> Option<Target> {
        let run = self.run.as_ref()?;
        if self.page != Page::Run || run.terminal || run.context.read_only {
            return None;
        }
        Some(Target {
            repo: self.repo().ok()?,
            id: run.id.clone(),
            revision: run.context.revision,
            is_subtask: run.context.is_subtask,
        })
    }

    pub(crate) fn stop_workflow(&mut self, target: Target) -> Result<()> {
        ensure!(
            self.stop_target().as_ref() == Some(&target),
            "当前运行已变更，请重新确认。"
        );
        ensure!(
            self.workflow_stop.is_none()
                && self
                    .job
                    .as_ref()
                    .is_none_or(|j| matches!(j.kind, JobKind::Round(_))),
            "请等待当前操作完成。"
        );
        self.workflow_stop = Some(Self::request_stop(target)?);
        self.notice = "停止中 · 正在核实执行进程是否退出".into();
        Ok(())
    }

    fn request_stop(target: Target) -> Result<Pending> {
        let (sender, reply) = mpsc::channel();
        let selected = target.clone();
        thread::Builder::new()
            .name("orbita workflow stop".into())
            .spawn(move || {
                let result = engine::tasks::stop(&selected.repo, &selected.id, selected.revision);
                let current = engine::inspect(&selected.repo, &selected.id);
                let _ = sender.send((result, current));
            })?;
        Ok(Pending { target, reply })
    }

    pub(super) fn poll_workflow_stop(&mut self) -> Result<bool> {
        let pending = self.workflow_stop.take().unwrap();
        let (receipt, snapshot) = match pending.reply.try_recv() {
            Err(TryRecvError::Empty) => {
                self.workflow_stop = Some(pending);
                return Ok(false);
            }
            result => {
                self.notice.clear();
                result.context("停止请求中断，请重新打开运行核实结果。")?
            }
        };
        ensure!(
            self.stop_target().as_ref() == Some(&pending.target),
            "运行已切换，请在原项目中查看停止结果。"
        );
        let terminal = snapshot.as_ref().is_ok_and(|run| run.terminal);
        let cancelled = snapshot.as_ref().is_ok_and(|run| run.phase == "cancelled");
        if let Ok(run) = snapshot.as_ref() {
            self.replace_details_run(run.clone());
        } else if let Some(run) = self.run.as_mut() {
            // Keep the visible evidence but revoke stale actions until reopen.
            run.context.read_only = true;
            run.can_advance = false;
            run.available_at = None;
        }
        if (receipt.is_ok() || terminal)
            && let Some(job) = self.job.take()
        {
            // The project round may still be executing another root. Drop the
            // progress stream without signalling stop or releasing the close guard.
            self.finishing_rounds
                .insert(pending.target.repo, job.receiver);
        }
        let receipt = receipt.context("停止失败，请核对当前运行状态。")?;
        snapshot.context("停止已提交，刷新失败，请重新打开运行。")?;
        ensure!(cancelled, "停止未完整确认，请检查运行记录。");
        self.notice = stop_notice(&receipt).inspect_err(|error| self.notice = error.to_string())?;
        Ok(true)
    }
}
