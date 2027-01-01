use super::{Desktop, sidebar::Template};
use crate::model::{Action, Model};
use anyhow::{Context as _, Result, ensure};
use gpui::{AsyncWindowContext, Context, PathPromptOptions, Window};
use orbita_app::engine::workflows::Workflow;
use std::path::{Path, PathBuf};

// Native panels complete asynchronously. Bind the choice to the original project
// and export selection, even if the window changes before macOS replies.
enum Request {
    Project { template: Option<Template> },
    Import,
    Workflow { name: String, copy: Box<Workflow> },
    Task { id: String, summary: bool },
}

impl Request {
    fn begin(model: &mut Model, action: &Action, template: Option<Template>) -> Result<Self> {
        model.perform(action.clone())?;
        Ok(match action {
            Action::ChooseFolder => Self::Project { template },
            Action::Import => Self::Import,
            Action::Export => Self::Workflow {
                name: format!("{}.json", model.library.title().replace(['/', ':'], "-")),
                copy: Box::new(
                    model
                        .library
                        .workflow
                        .as_ref()
                        .context("请选择工作流。")?
                        .clone(),
                ),
            },
            Action::ExportTask | Action::ExportSummary => Self::Task {
                id: model.run.as_ref().context("请选择任务。")?.id.clone(),
                summary: matches!(action, Action::ExportSummary),
            },
            _ => unreachable!("only file actions open panels"),
        })
    }

    async fn choose(&self, cx: &mut AsyncWindowContext) -> Result<Option<PathBuf>> {
        let name = match self {
            Self::Workflow { name, .. } => name.clone(),
            Self::Task { summary: true, .. } => "orbita-summary.md".into(),
            Self::Task { id, .. } => format!("{id}.md"),
            Self::Project { .. } | Self::Import => {
                let folder = matches!(self, Self::Project { .. });
                let options = PathPromptOptions {
                    files: !folder,
                    directories: folder,
                    multiple: false,
                    prompt: Some(
                        if folder {
                            "选择项目目录"
                        } else {
                            "导入 YAML 或 JSON 工作流"
                        }
                        .into(),
                    ),
                };
                let picker = cx.update(|_, app| app.prompt_for_paths(options))?;
                return picker
                    .await
                    .context("文件选择器意外关闭。")??
                    .map(|mut paths| paths.pop().context("无法打开所选路径。"))
                    .transpose();
            }
        };
        let directory = std::env::home_dir().context("无法定位用户主目录。")?;
        let picker = cx.update(|_, app| app.prompt_for_new_path(&directory, Some(&name)))?;
        picker.await.context("保存对话框意外关闭。")?
    }

    fn finish(
        self,
        model: &mut Model,
        project: Option<&Path>,
        path: Option<PathBuf>,
    ) -> Result<()> {
        let Some(path) = path else { return Ok(()) };
        ensure!(model.busy().is_none(), "请等待当前操作完成。");
        ensure!(model.library.project() == project, "项目已切换，请重试。");
        match self {
            Self::Project { .. } => model.select_folder(path),
            Self::Import => model.import(&path),
            Self::Workflow { copy, .. } => {
                copy.save(&path)
                    .with_context(|| format!("无法导出到 {}", path.display()))?;
                model.notice = "已导出工作流".into();
                Ok(())
            }
            Self::Task { id, summary } => {
                ensure!(
                    model.run.as_ref().is_some_and(|run| run.id == id),
                    "任务已切换，请重试。"
                );
                model.export_task(path, summary)
            }
        }
    }
}

impl Desktop {
    pub(super) fn file_action(
        &mut self,
        action: &Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            action,
            Action::ChooseFolder
                | Action::Import
                | Action::Export
                | Action::ExportTask
                | Action::ExportSummary
        ) {
            return false;
        }
        let template = if matches!(action, Action::ChooseFolder) {
            self.take_folder_template()
        } else {
            None
        };
        match Request::begin(&mut self.model, action, template) {
            Err(error) => self.error(error, window, cx),
            Ok(request) => {
                let topic_template = match &request {
                    Request::Project { template } => template.clone(),
                    _ => None,
                };
                let project = self.model.library.project().map(ToOwned::to_owned);
                cx.spawn_in(window, async move |desktop, cx| {
                    let selection = request.choose(cx).await;
                    let selected_folder = selection.as_ref().is_ok_and(Option::is_some);
                    let _ = desktop.update_in(cx, |desktop, window, cx| {
                        let importing =
                            matches!(request, Request::Import) && matches!(selection, Ok(Some(_)));
                        let choosing_project = matches!(request, Request::Project { .. })
                            && desktop.model.library.project() == project.as_deref();
                        desktop.flush_inputs(cx);
                        let result = selection.and_then(|path| {
                            request.finish(&mut desktop.model, project.as_deref(), path)
                        });
                        let switched = choosing_project
                            && desktop.model.library.project() != project.as_deref();
                        if switched || (importing && result.is_ok()) {
                            desktop.board = Default::default();
                            desktop.build = Default::default();
                            desktop.inspector = Default::default();
                            desktop.rules = Default::default();
                            window.focus(&desktop.focus, cx);
                        }
                        if switched {
                            desktop.live = Default::default();
                            desktop.work = Default::default();
                            desktop.operations = Default::default();
                            desktop.inputs = Default::default();
                        }
                        match result {
                            Err(error) => desktop.error(error, window, cx),
                            Ok(()) => {
                                if selected_folder
                                    && switched
                                    && let Some(template) = topic_template
                                {
                                    desktop.continue_folder_template(template, window, cx);
                                }
                                desktop.after_update(window, cx);
                            }
                        }
                    });
                })
                .detach();
                cx.notify();
            }
        }
        true
    }
}
