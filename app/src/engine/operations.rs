use super::{Run, inspect};
use anyhow::Result;
use orbita::{
    Channel, Runtime,
    operations::{Health, Operations, TaskOperation},
};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct Response {
    pub state: Operations,
    pub run: Option<Run>,
    pub notice: String,
}

fn runtime(dir: &Path) -> Result<Runtime> {
    Runtime::open(dir)
        .map_err(|_| anyhow::anyhow!("无法打开项目，请检查 Git、项目配置和本地状态目录。"))
}

fn inventory(rt: &Runtime, id: Option<&str>) -> Result<Operations> {
    rt.operations(id)
        .map_err(|_| anyhow::anyhow!("无法读取运行控制，请检查项目状态并刷新。"))
}

fn response(dir: &Path, mut state: Operations, mut notice: String) -> Response {
    let run = state
        .selected
        .as_deref()
        .and_then(|id| inspect(dir, id).ok());
    if state.selected.is_some() && run.is_none() {
        state.task = None;
        notice.push_str(" 任务快照无法更新，请重新打开任务。");
    }
    Response { state, run, notice }
}

pub fn sync(
    dir: &Path,
    review: Operations,
    channels: &BTreeSet<Channel>,
    stop: Arc<AtomicBool>,
) -> Result<Response> {
    let mut rt = runtime(dir)?;
    rt.stop = stop;
    let result = rt.run_operator_channels(&review, channels);
    let state = inventory(&rt, review.selected.as_deref())?;
    let notice = if rt.stop.load(Ordering::Acquire) {
        "已请求停止，部分渠道可能已执行。"
    } else if result.as_ref().is_ok_and(|r| {
        r.as_ref()
            .is_some_and(|v| v["workspace_lifecycle"] == "off")
    }) {
        "工作树调度已关闭，未同步。"
    } else if !matches!(result, Ok(Some(_))) {
        "同步未完成，请核对配置、任务状态和项目锁。"
    } else if channels.iter().any(|kind| {
        state
            .channels
            .get(kind)
            .is_none_or(|c| c.health != Health::Ok)
    }) {
        "有渠道失败、延后或未绑定，请查看渠道记录。"
    } else {
        "已运行一轮，请查看渠道记录和发布回执。"
    };
    Ok(response(dir, state, notice.into()))
}

pub fn refresh(dir: &Path, id: Option<&str>) -> Result<Response> {
    let state = inventory(&runtime(dir)?, id)?;
    Ok(response(dir, state, String::new()))
}

pub fn apply(dir: &Path, review: &Operations, action: TaskOperation) -> Result<Response> {
    let rt = runtime(dir)?;
    let (ok, failed) = match action {
        TaskOperation::RecoverRun => (
            "已处理本次中断，请核对任务状态后再推进。",
            "未能恢复本次执行，请检查项目锁和最新任务状态。",
        ),
        TaskOperation::Restore => (
            "已核对本地工作树和检查点。",
            "恢复未完成，请检查任务归属、项目锁和检查点。",
        ),
        TaskOperation::RetryEditor => (
            "Editor 已确认发布，请查看回执。",
            "Editor 未确认发布，请检查目标和最新作业状态。",
        ),
    };
    let result = rt.apply_task_operation(review, action);
    let state = inventory(&rt, review.selected.as_deref())?;
    Ok(response(
        dir,
        state,
        if result.is_ok() { ok } else { failed }.into(),
    ))
}
