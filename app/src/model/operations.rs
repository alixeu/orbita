use super::*;
use orbita::{
    Channel,
    operations::{Operations, TaskOperation},
};

pub(super) use operations::Response;
use orbita_app::engine::operations;

impl Model {
    pub fn channel_available(&self, kind: Channel) -> bool {
        self.page == Page::Controls
            && self
                .operation_review()
                .is_ok_and(|review| review.channels.get(&kind).is_some_and(|c| c.configured))
    }

    pub fn can_sync(&self) -> bool {
        !self.channels.is_empty()
            && self.library.project().is_some()
            && !self.project_running()
            && self
                .channels
                .iter()
                .all(|&kind| self.channel_available(kind))
    }

    pub(super) fn sync_channels(&mut self) -> Result<()> {
        ensure!(self.can_sync(), "请先选择可用的同步渠道。");
        let review = self.operation_review()?.clone();
        let channels = std::mem::take(&mut self.channels);
        self.spawn_round(
            "正在同步渠道与推进队列",
            move |dir, cancel, _| {
                Ok(Update::Operations(Box::new(operations::sync(
                    dir, review, &channels, cancel,
                )?)))
            },
        )
    }

    pub(super) fn operation_review(&self) -> Result<&Operations> {
        let state = self.operations.as_ref().context("请先刷新运行控制。")?;
        ensure!(
            self.page == Page::Controls
                && self
                    .run
                    .as_ref()
                    .is_none_or(|r| !r.context.damaged && !r.context.read_only)
                && state.selected.as_deref() == self.run.as_ref().map(|r| r.id.as_str())
                && (state.selected.is_none() || state.task.as_ref().is_some_and(|t| !t.read_only)),
            "任务已变更或仅可查看，请刷新运行控制。"
        );
        Ok(state)
    }

    pub(super) fn refresh_operations(&mut self) -> Result<()> {
        self.channels.clear();
        self.operations = None;
        if self.library.project().is_none() {
            return Ok(());
        }
        let id = self.run.as_ref().map(|r| r.id.clone());
        self.spawn("检查工作树与渠道", move |dir| {
            Ok(Update::Operations(Box::new(operations::refresh(
                dir,
                id.as_deref(),
            )?)))
        })
    }

    pub(super) fn task_operation(&mut self, action: TaskOperation) -> Result<()> {
        let review = self.operation_review()?.clone();
        let task = review.task.as_ref().context("请选择任务。")?;
        let label = match action {
            TaskOperation::RecoverRun => {
                ensure!(
                    matches!(
                        task.interrupted,
                        orbita::operations::RunRecovery::Available { .. }
                    ),
                    "没有可恢复的中断执行，请刷新状态。"
                );
                "正在核对中断执行"
            }
            TaskOperation::Restore => {
                ensure!(task.can_restore, "没有可恢复的本地检查点。");
                "正在恢复工作树"
            }
            TaskOperation::RetryEditor => {
                ensure!(task.retry_version.is_some(), "没有可重试的当前发布作业。");
                "正在重试 Editor 发布"
            }
        };
        self.spawn(label, move |dir| {
            Ok(Update::Operations(Box::new(operations::apply(
                dir, &review, action,
            )?)))
        })
    }

    pub(super) fn receive_operations(&mut self, response: Response) -> Result<()> {
        ensure!(
            self.page == Page::Controls
                && response.state.selected.as_deref() == self.run.as_ref().map(|r| r.id.as_str()),
            "任务已变更，请刷新运行控制。"
        );
        if let Some(run) = response.run {
            self.replace_details_run(run);
        }
        self.operations = Some(response.state);
        self.notice = response.notice;
        Ok(())
    }
}
