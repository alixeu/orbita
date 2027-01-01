use super::*;

use orbita_app::engine::Source;

#[derive(Clone)]
pub(crate) struct Todo {
    pub index: usize,
    pub step: String,
    boundary: Option<i64>,
    pub completed: bool,
    pub task: Option<String>,
    revision: Option<i64>,
    pub phase: String,
    pub reason: Option<String>,
    pub retry_hold: Option<String>,
}

pub(crate) fn todo_rows(plan: &[Value], links: &[Value]) -> Vec<Todo> {
    plan.iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let step = item["step"].as_str().filter(|s| !s.trim().is_empty())?;
            let boundary = item["boundary"].as_i64();
            let link = boundary.and_then(|boundary| {
                links.iter().find(|link| {
                    link["index"] == index && link["step"] == step && link["boundary"] == boundary
                })
            });
            Some(Todo {
                index,
                step: step.into(),
                boundary,
                completed: link
                    .and_then(|l| l["completed"].as_bool())
                    .unwrap_or(item["status"] == "completed"),
                task: link.and_then(|l| l["task_id"].as_str()).map(str::to_owned),
                revision: link.and_then(|l| l["revision"].as_i64()),
                retry_hold: link
                    .and_then(|l| l["retry_hold"].as_str())
                    .map(str::to_owned),
                reason: link.and_then(|l| l["reason"].as_str()).map(str::to_owned),
                phase: link
                    .and_then(|l| l["phase"].as_str())
                    .unwrap_or_default()
                    .into(),
            })
        })
        .collect()
}

impl Todo {
    pub fn retryable(&self) -> bool {
        !self.completed
            && self.task.is_some()
            && self.retry_hold.is_none()
            && matches!(self.phase.as_str(), "failed" | "cancelled" | "blocked")
    }
}

pub(crate) fn has_active_todos(plan: &[Value], links: &[Value]) -> bool {
    todo_rows(plan, links).iter().any(|todo| {
        todo.task.is_some()
            && !todo.completed
            && todo.retry_hold.as_deref() != Some("unavailable")
            && !todo.retryable()
            && !todo.phase.is_empty()
    })
}

impl Model {
    pub(crate) fn sync_todos(
        &mut self,
        project: &Path,
        thread: &str,
        plan: &[Value],
        links: &[Value],
    ) -> bool {
        if self.library.project() != Some(project) {
            return false;
        }
        let Some(chat) = self.talk.as_mut().filter(|t| t.id == thread) else {
            return false;
        };
        let mut changed = false;
        for todo in todo_rows(plan, links) {
            if todo.completed
                && todo.task.is_some()
                && let Some(item) = chat.plan.get_mut(todo.index)
                && *item == plan[todo.index]
                && item["status"] != "completed"
            {
                item["status"] = Value::from("completed");
                changed = true;
            }
        }
        changed
    }

    pub(super) fn validate_todo(
        &self,
        thread: &str,
        index: usize,
        step: &str,
        boundary: i64,
    ) -> Result<()> {
        let item = self
            .talk
            .as_ref()
            .filter(|t| t.id == thread)
            .and_then(|t| t.plan.get(index))
            .context("来源会话或计划已切换。")?;
        ensure!(
            item["step"] == step
                && item["boundary"] == boundary
                && matches!(item["status"].as_str(), Some("pending" | "in_progress")),
            "事项已变更或完成，请刷新计划。"
        );
        Ok(())
    }

    pub(crate) fn open_todo(
        &mut self,
        project: &Path,
        thread: &str,
        todo: &Todo,
        retry: bool,
    ) -> Result<()> {
        ensure!(
            self.page == Page::Chat && self.library.project() == Some(project),
            "来源项目已切换。"
        );
        let boundary = todo
            .boundary
            .context("缺少事项标识，请刷新计划后再派单。")?;
        ensure!(
            self.talk.as_ref().is_some_and(|t| t.id == thread
                && t.plan
                    .get(todo.index)
                    .is_some_and(|i| i["step"] == todo.step && i["boundary"] == boundary)),
            "来源事项已切换。"
        );
        self.sync_chat_draft()?;
        let retry_of = if retry {
            ensure!(todo.retryable(), "该任务当前无法重新派单。");
            Some(
                todo.task
                    .clone()
                    .zip(todo.revision)
                    .context("请刷新任务记录。")?,
            )
        } else if let Some(task) = &todo.task {
            return self.perform(Action::OpenRun(task.clone()));
        } else {
            None
        };
        self.validate_todo(thread, todo.index, &todo.step, boundary)?;
        self.perform(Action::Prepare(true))?;
        self.launch.source = Source::Todo {
            thread: thread.into(),
            index: todo.index,
            step: todo.step.clone(),
            boundary,
            retry_of,
        };
        Ok(())
    }
}
