use super::*;
use orbita_app::engine::Source;
use serde_json::json;

#[derive(Default)]
pub struct LaunchState {
    pub publish: bool,
    pub source: Source,
    answer: Option<QuotedAnswer>,
    checked: Option<Admission>,
    target: Option<String>,
    topic_project: Option<PathBuf>,
    initial: String,
    restored: bool,
    creating: bool,
    created_preview: Option<String>,
}

struct QuotedAnswer {
    text: String,
    linked: bool,
}

/// Text is the only launch input that survives leaving its form. Never retain
/// preflight, publication, or a pending decision as part of the draft.
struct Brief {
    // A parked excerpt must not reopen as a full conversation handoff.
    quoted: bool,
    project: Option<PathBuf>,
    source: Source,
    target: String,
    // Only the last active override may resume automatically, and only if
    // the source text it was based on has not changed.
    resume_from: Option<String>,
    text: String,
}

impl Brief {
    fn belongs_to(
        &self,
        project: Option<&Path>,
        source: &Source,
        target: &str,
        quoted: bool,
    ) -> bool {
        self.quoted == quoted
            && self.project.as_deref() == project
            && &self.source == source
            && self.target == target
    }
}

struct Preview {
    uid: String,
    title: String,
    source: Page,
    blank: Option<[String; 3]>,
    text: String,
}

#[derive(Default)]
pub(super) struct Drafts {
    briefs: Vec<Brief>,
    preview: Option<Preview>,
    parked: Vec<Preview>,
}

#[derive(PartialEq)]
pub(super) struct Admission {
    definition: Value,
    copy: String,
    project: PathBuf,
    brief: String,
    publish: bool,
    source: Source,
    policy: Option<engine::LaunchPolicy>,
}

impl Model {
    pub fn github_sync_declared(&self) -> bool {
        self.library.workflow.as_ref().is_some_and(|flow| {
            orbita::github_editor::definition_sync_configured(flow.definition())
        })
    }

    /// The checked editor is the binding for required publication and only a
    /// provisional destination for optional hooks, which can run much later.
    pub fn checked_destination(&self) -> Option<String> {
        if !self.github_sync_declared() || !self.preflight_valid() {
            return None;
        }
        self.launch.checked.as_ref()?.policy.as_ref()?.destination()
    }
}

impl LaunchState {
    pub(super) fn create_from_picker(&mut self) {
        self.creating = true;
    }

    pub fn invalidate(&mut self) {
        self.checked = None;
    }
}

impl LaunchState {
    pub fn answer_linked(&self) -> Option<bool> {
        self.answer.as_ref().map(|answer| answer.linked)
    }

    pub fn toggle_answer_link(&mut self) {
        if let Some(answer) = &mut self.answer {
            answer.linked = !answer.linked;
            self.invalidate();
        }
    }

    pub fn has_source(&self) -> bool {
        !matches!(self.source, Source::New)
    }

    pub fn origin_page(&self) -> Page {
        match self.source {
            Source::New => Page::Studio,
            Source::Chat(_) | Source::Todo { .. } => Page::Chat,
            Source::Review(_) => Page::Review,
        }
    }

    pub fn file(&self) -> Option<&str> {
        match &self.source {
            Source::Review(value) => value["path"].as_str(),
            _ => None,
        }
    }
}

impl Model {
    pub fn has_template_preview(&self) -> bool {
        self.drafts.preview.is_some() || !self.value(Key::TemplateText).is_empty()
    }

    pub fn parked_templates(&self) -> Vec<(String, String)> {
        self.drafts
            .parked
            .iter()
            .rev()
            .map(|p| (p.uid.clone(), format!("原始草稿 · {}", p.title)))
            .collect()
    }

    fn park_preview(&mut self) {
        if let Some(mut preview) = self.drafts.preview.take() {
            preview.text = self.inputs.remove(&Key::TemplateText).unwrap_or_default();
            self.drafts.parked.push(preview);
        }
    }

    pub(super) fn restore_template(&mut self, uid: &str) -> Result<()> {
        let index = self
            .drafts
            .parked
            .iter()
            .position(|p| p.uid == uid)
            .context("找不到这份原始草稿。")?;
        let mut preview = self.drafts.parked.remove(index);
        self.leave_launch();
        self.park_preview();
        self.inputs
            .insert(Key::TemplateText, std::mem::take(&mut preview.text));
        self.preview_source = preview.source;
        self.drafts.preview = Some(preview);
        self.page = Page::Preview;
        Ok(())
    }

    pub(super) fn return_to_blank(&mut self) {
        if let Some(fields) = self.drafts.preview.as_ref().and_then(|p| p.blank.as_ref()) {
            for (key, text) in [Key::TemplateName, Key::EntryId, Key::EntryPrompt]
                .into_iter()
                .zip(fields)
            {
                self.inputs.entry(key).or_insert_with(|| text.clone());
            }
        }
    }

    pub(super) fn blank_preview(&mut self) -> Result<()> {
        let name = self.value(Key::TemplateName).trim();
        let entry = self.value(Key::EntryId).trim();
        let prompt = self.value(Key::EntryPrompt);
        ensure!(
            !name.is_empty() && !entry.is_empty() && !prompt.trim().is_empty(),
            "请填写工作流名称、入口角色 ID 和角色指令。"
        );
        let raw = json!({"name":name,"entry":entry,"roles":{(entry):{"prompt":prompt}}});
        self.preview_template(raw)?;
        let fields = [Key::TemplateName, Key::EntryId, Key::EntryPrompt]
            .map(|key| self.inputs.remove(&key).unwrap_or_default());
        if let Some(preview) = &mut self.drafts.preview {
            preview.blank = Some(fields);
        }
        Ok(())
    }

    pub(super) fn preview_template(&mut self, definition: Value) -> Result<()> {
        let draft = Workflow::from_text(&definition.to_string())?;
        let text = serde_json::to_string_pretty(draft.definition())?;
        if self.page != Page::Preview {
            self.preview_source = self.page;
        }
        // Keep even invalid or deliberately emptied edits. Validation of the
        // incoming candidate must succeed before replacing the visible buffer.
        self.park_preview();
        let uid = uuid::Uuid::new_v4().to_string();
        self.launch.created_preview = self.launch.creating.then(|| uid.clone());
        self.drafts.preview = Some(Preview {
            uid,
            blank: None,
            title: draft.name,
            source: self.preview_source,
            text: String::new(),
        });
        self.inputs.insert(Key::TemplateText, text);
        self.page = Page::Preview;
        Ok(())
    }

    pub(super) fn save_template(&mut self) -> Result<()> {
        ensure!(self.page == Page::Preview, "请先打开要保存的草稿。");
        let workflow = Workflow::from_text(self.value(Key::TemplateText))?;
        let from_picker = self
            .drafts
            .preview
            .as_ref()
            .is_some_and(|p| self.launch.created_preview.as_ref() == Some(&p.uid));
        self.library.create(workflow)?;
        if let Some(fields) = self.drafts.preview.as_ref().and_then(|p| p.blank.as_ref()) {
            let keys = [Key::TemplateName, Key::EntryId, Key::EntryPrompt];
            if keys
                .iter()
                .zip(fields)
                .all(|(&key, text)| self.value(key) == text)
            {
                for k in keys {
                    self.inputs.remove(&k);
                }
            }
        }
        self.inputs.remove(&Key::TemplateText);
        self.drafts.preview = None;
        self.launch.invalidate();
        if from_picker {
            self.enter_launch()?;
        } else {
            self.leave_launch();
            self.open_studio_selection()?;
        }
        self.notice = "已保存新模板".into();
        Ok(())
    }

    pub(super) fn unsaved_launch(&self) -> bool {
        !self.drafts.briefs.is_empty()
            || self.launch.target.is_some() && self.value(Key::Brief) != self.launch.initial
    }

    fn parked_briefs(&self) -> impl Iterator<Item = usize> + '_ {
        self.drafts
            .briefs
            .iter()
            .enumerate()
            .filter_map(|(index, draft)| {
                draft
                    .belongs_to(
                        self.library.project(),
                        &self.launch.source,
                        self.launch.target.as_deref()?,
                        self.launch.answer.is_some(),
                    )
                    .then_some(index)
            })
    }

    pub fn brief_choices(&self) -> (bool, usize) {
        (self.launch.restored, self.parked_briefs().count())
    }

    fn park_brief(&mut self) {
        self.park_brief_for(self.library.project().map(Path::to_owned).as_deref());
    }

    fn park_brief_for(&mut self, project: Option<&Path>) {
        let text = self.inputs.remove(&Key::Brief).unwrap_or_default();
        let Some(target) = &self.launch.target else {
            return;
        };
        let source = &self.launch.source;
        let quoted = self.launch.answer.is_some();
        self.drafts.briefs.retain_mut(|b| {
            if !b.belongs_to(project, source, target, quoted) {
                return true;
            }
            b.resume_from = None;
            b.text != text
        });
        if text != self.launch.initial {
            self.drafts.briefs.push(Brief {
                quoted,
                project: project.map(Path::to_owned),
                source: source.clone(),
                target: target.clone(),
                resume_from: Some(self.launch.initial.clone()),
                text,
            });
        }
    }

    /// Zero selects the current saved or handoff text. Park the active edits
    /// at the back so repeated selection of the first draft visits each one.
    pub(super) fn switch_brief(&mut self, index: usize) -> Result<()> {
        ensure!(
            self.page == Page::Launch && self.launch.target.is_some(),
            "请先打开任务简报。"
        );
        let text = if index == 0 {
            self.launch.initial.clone()
        } else {
            let slot = self
                .parked_briefs()
                .nth(index - 1)
                .context("暂存简报已更改。")?;
            self.drafts.briefs.remove(slot).text
        };
        self.park_brief();
        self.launch.restored = index != 0;
        if let Some(answer) = &mut self.launch.answer {
            answer.linked = false;
        }
        self.launch.publish = false;
        self.launch.invalidate();
        self.inputs.insert(Key::Brief, text);
        Ok(())
    }

    pub(super) fn leave_launch(&mut self) {
        self.park_brief();
        self.launch = LaunchState::default();
    }

    pub(super) fn choose_launch_target(&mut self) {
        let source = self.launch.source.clone();
        self.park_brief();
        let answer = self.launch.answer.take();
        self.launch = LaunchState::default();
        self.launch.source = source;
        self.launch.answer = answer.map(|mut answer| {
            answer.linked = false;
            answer
        });
        self.page = Page::Pick;
    }

    pub(super) fn enter_launch(&mut self) -> Result<()> {
        let target = self.library.active().context("请先选择模板。")?.to_owned();
        let source = self.launch.source.clone();
        let initial = match &source {
            Source::New => self.library.selected_design()?.brief,
            Source::Todo {
                thread,
                index,
                step,
                boundary,
                ..
            } => {
                self.validate_todo(thread, *index, step, *boundary)?;
                step.clone()
            }
            Source::Chat(id) => {
                let chat = self
                    .talk
                    .as_ref()
                    .filter(|chat| &chat.id == id)
                    .context("来源会话已切换，请重新选择。")?;
                self.launch.answer.as_ref().map_or_else(
                    || chat.handoff_brief().to_owned(),
                    |answer| answer.text.clone(),
                )
            }
            Source::Review(selection) => {
                let path = selection["path"].as_str().context("请选择文件。")?;
                let base = selection["base"].as_str().context("请刷新 Git 审查。")?;
                format!(
                    "Review and fix the selected changes in {path} against {base}. Verify the fix with focused tests."
                )
            }
        };
        self.park_brief();
        let answer = self.launch.answer.take();
        let project = self.library.project();
        // A newly saved copy or a new user turn wins over an older override.
        // Drop only identical text. Empty and whitespace-only edits are drafts.
        self.drafts.briefs.retain(|b| {
            !b.belongs_to(project, &source, &target, answer.is_some()) || b.text != initial
        });
        let slot = self.drafts.briefs.iter().rposition(|b| {
            b.belongs_to(project, &source, &target, answer.is_some())
                && b.resume_from.as_ref() == Some(&initial)
        });
        let text = slot
            .map(|i| self.drafts.briefs.remove(i).text)
            .unwrap_or_else(|| initial.clone());
        self.inputs.insert(Key::Brief, text);
        self.launch = LaunchState {
            target: Some(target),
            initial,
            restored: slot.is_some(),
            answer,
            source,
            ..Default::default()
        };
        self.page = Page::Launch;
        Ok(())
    }

    pub(super) fn prepare_answer(&mut self, text: String) -> Result<()> {
        self.prepare_launch(true)?;
        self.launch.answer = Some(QuotedAnswer {
            text,
            linked: false,
        });
        Ok(())
    }

    pub(super) fn prepare_launch(&mut self, handoff: bool) -> Result<()> {
        self.leave_launch();
        if handoff {
            let chat = self.talk.as_ref().context("请先打开会话。")?;
            self.launch.source = Source::Chat(chat.id.clone());
        }
        if handoff || self.library.workflow.is_none() {
            self.page = Page::Pick;
            Ok(())
        } else {
            self.enter_launch()
        }
    }

    /// A sidebar topic starts with only the submitted text and saved definition.
    /// Keep parked drafts available without resuming a handoff or template brief.
    pub fn prepare_topic(&mut self, project: PathBuf, key: &str, brief: &str) -> Result<()> {
        ensure!(self.job.is_none(), "请等待当前操作完成。");
        ensure!(!brief.trim().is_empty(), "请输入本次简报。");
        ensure!(
            !self.studio.dirty() && !self.studio.overlay(),
            "请先保存修改并关闭工作流编辑面板。"
        );
        ensure!(
            self.library.projects().contains(&project)
                && project.is_dir()
                && project.canonicalize()? == project,
            "目标项目已更改，请重新打开项目。"
        );
        // Reject missing or invalid definitions before detaching the current project.
        self.library.design(key)?;
        self.switch_project(project.clone(), false)?;
        self.library.select(key)?;
        self.leave_launch();
        self.launch.target = Some(key.to_owned());
        self.launch.topic_project = Some(project);
        self.inputs.insert(Key::Brief, brief.to_owned());
        self.settings_open = false;
        self.notice.clear();
        self.page = Page::Launch;
        Ok(())
    }

    pub(super) fn changing_project(&mut self, path: PathBuf, resume_page: bool) -> Result<()> {
        let previous = self.library.project().map(Path::to_owned);
        let resume = resume_page
            && self.page == Page::Launch
            && self.launch.topic_project.is_none()
            && !self.launch.has_source();
        // A failed preference write must leave the visible topic and its binding intact.
        self.library.choose_project(path)?;
        self.park_brief_for(previous.as_deref());
        self.launch = LaunchState::default();
        if previous.is_none() {
            for draft in &mut self.drafts.briefs {
                if draft.project.is_none() && draft.source == Source::New {
                    draft.project = self.library.project().map(Path::to_owned);
                }
            }
        }
        if resume {
            self.enter_launch()?;
        } else if self.page == Page::Launch {
            self.page = Page::Chat;
        }
        Ok(())
    }

    pub(super) fn forget_launch_for(&mut self, key: &str) {
        if self.launch.target.as_deref() == Some(key) {
            self.leave_launch();
        }
        self.drafts.briefs.retain(|b| b.target != key);
    }

    pub(super) fn raw_drafts_pending(&self) -> bool {
        !self.drafts.parked.is_empty()
            || self.has_template_preview()
            || [Key::TemplateName, Key::EntryId, Key::EntryPrompt]
                .iter()
                .any(|k| !self.value(*k).is_empty())
    }

    pub(super) fn prepare_repair(&mut self) -> Result<()> {
        let review = self.review.as_ref().context("请先刷新 Git 审查。")?;
        let selection = review.selection(self.file)?;
        self.leave_launch();
        self.launch.source = Source::Review(selection);
        self.page = Page::Pick;
        Ok(())
    }

    // Both operations use the definition the user saw when they chose the copy.
    fn with_selected_workflow(
        &mut self,
        label: &'static str,
        work: impl FnOnce(&Path, &Path, bool) -> Result<Update> + Send + 'static,
    ) -> Result<()> {
        let workflow = self
            .library
            .workflow
            .as_ref()
            .context("请选择工作流。")?
            .clone();
        let key = self.library.active().context("请选择工作流。")?;
        let saved = Workflow::read_copy(&self.library.path_for(key)?)?;
        ensure!(
            saved.definition() == workflow.definition(),
            "工作流模板已更改，请重新选择并预检。"
        );
        let publish = self.launch.publish;
        self.spawn(label, move |dir| {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("workflow.json");
            workflow.save(&path)?;
            work(dir, &path, publish)
        })
    }

    fn admission(&self, policy: Option<engine::LaunchPolicy>) -> Result<Admission> {
        ensure!(self.page == Page::Launch, "请先选择模板并填写简报。");
        let workflow = self.library.workflow.as_ref().context("请选择工作流。")?;
        ensure!(
            self.launch.target.as_deref() == self.library.active(),
            "目标模板已更改，请重新选择。"
        );
        if let Some(project) = &self.launch.topic_project {
            ensure!(
                self.library.project() == Some(project.as_path())
                    && !self.launch.has_source()
                    && project.is_dir()
                    && project.canonicalize()? == *project,
                "主题的项目或来源已更改，请重新创建主题。"
            );
        }
        let brief = self.value(Key::Brief);
        ensure!(!brief.trim().is_empty(), "请输入本次简报。");
        let mode = orbita::workflow::delivery_mode(workflow.definition())?;
        ensure!(
            self.launch.file().is_none() || mode.is_development(),
            "修复任务需要代码交付工作流。"
        );
        mode.spec_from_text(brief)?;
        Ok(Admission {
            definition: workflow.definition().clone(),
            copy: self
                .library
                .active()
                .context("请选择已保存的模板。")?
                .into(),
            project: self.repo()?,
            brief: brief.into(),
            publish: self.launch.publish,
            // Keep the chat as the draft owner. Only an explicit link gives the
            // launched workflow a source receipt and access to the conversation.
            source: if self.launch.answer_linked() == Some(false) {
                Source::New
            } else {
                self.launch.source.clone()
            },
            policy,
        })
    }

    pub fn preflight_valid(&self) -> bool {
        self.launch.checked.as_ref().is_some_and(|checked| {
            self.admission(checked.policy.clone())
                .is_ok_and(|stamp| &stamp == checked)
        })
    }

    pub(super) fn checked_launch(&mut self, checked: Admission) -> Result<()> {
        ensure!(
            self.admission(checked.policy.clone())? == checked,
            "派单内容已更改，请重新预检。"
        );
        self.launch.checked = Some(checked);
        Ok(())
    }

    pub(super) fn preflight(&mut self) -> Result<()> {
        self.launch.invalidate();
        let mut checked = self.admission(None)?;
        self.with_selected_workflow(
            "检查项目配置与工作流",
            move |dir, path, publish| {
                checked.policy = Some(engine::preflight(
                    dir,
                    path,
                    publish,
                    &checked.definition,
                    &checked.copy,
                )?);
                Ok(Update::Tracking(Box::new(tracking::Response::Checked(
                    Box::new(checked),
                ))))
            },
        )
    }

    pub(super) fn start(&mut self) -> Result<()> {
        ensure!(
            self.preflight_valid(),
            "简报、项目、模板或发布要求尚未预检，请重新预检。"
        );
        let checked = self.launch.checked.take().context("请先预检。")?;
        self.with_selected_workflow("正在冻结工作流", move |dir, path, publish| {
            // Handoffs and repairs may resolve to an existing task.
            let (notice, thread) = match &checked.source {
                Source::New => ("任务已入队", None),
                Source::Review(_) => ("已打开关联任务", None),
                Source::Chat(id) | Source::Todo { thread: id, .. } => {
                    ("已打开关联任务", Some(id.clone()))
                }
            };
            let run = engine::launch_checked(
                dir,
                path,
                &checked.brief,
                checked.source,
                publish,
                checked.policy.as_ref().context("请先预检。")?,
            )?;
            // The handoff receipt is now in the source history. A read failure
            // must not turn a successful launch into a second dispatch.
            let source =
                thread.map(|id| engine::sessions::source_history(dir, &id, &id).map(Box::new));
            Ok(Update::Launched {
                run: Box::new(run),
                notice,
                source,
            })
        })
    }

    pub fn run_refresh_at(&self) -> Option<i64> {
        if !matches!(self.page, Page::Run | Page::Controls) {
            return None;
        }
        self.run.as_ref()?.available_at
    }

    pub(super) fn refresh_due_run(&mut self, now: i64) -> Result<bool> {
        if self.run_refresh_at().is_none_or(|at| at > now) {
            return Ok(false);
        }
        // A deadline is a reason to inspect, never permission to execute.
        // Consume it once so an offline repository cannot loop on errors.
        let run = self.run.as_mut().context("请选择任务。")?;
        run.available_at = None;
        if self.page == Page::Controls {
            self.refresh_operations()?;
            return Ok(true);
        }
        let id = run.id.clone();
        self.spawn("刷新任务状态", move |dir| {
            Ok(Update::Refreshed(
                Box::new(engine::inspect(dir, &id)?),
                None,
            ))
        })?;
        Ok(true)
    }

    pub(super) fn retry(&mut self, id: &str, event: i64) -> Result<()> {
        ensure!(
            self.run
                .as_ref()
                .is_some_and(|run| run.id == id && run.retry_event() == Some(event)),
            "任务状态已更改，请刷新后重试。"
        );
        self.start_round(false, Some(event))
    }

    pub(super) fn spawn_round(
        &mut self,
        label: &'static str,
        work: impl FnOnce(&Path, Arc<AtomicBool>, mpsc::SyncSender<Run>) -> Result<Update>
        + Send
        + 'static,
    ) -> Result<()> {
        ensure!(!self.project_running(), "该项目已有后台轮次，请等待结束。");
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let (sender, progress) = mpsc::sync_channel(1);
        let repo = self.repo()?;
        self.spawn_worker(label, JobKind::Round(Round { stop, progress }), move || {
            work(&repo, cancel, sender)
        })
    }

    pub(super) fn start_round(&mut self, continuous: bool, retry: Option<i64>) -> Result<()> {
        ensure!(
            matches!(self.page, Page::Run | Page::Controls),
            "请从运行页推进任务。"
        );
        let run = self
            .run
            .as_ref()
            .filter(|run| !run.context.read_only)
            .context("请选择可运行的任务。")?;
        let id = run.id.clone();
        let label = if retry.is_some() {
            "正在重试当前任务"
        } else if continuous {
            "正在连续推进本地队列"
        } else {
            "正在推进项目队列"
        };
        self.spawn_round(label, move |dir, cancel, sender| {
            let report = |snapshot| {
                let _ = sender.try_send(snapshot);
            };
            let run = if let Some(event) = retry {
                match engine::retry(dir, &id, event, cancel, report) {
                    Ok(run) => run,
                    Err(error) => {
                        let Ok(current) = engine::inspect(dir, &id) else {
                            return Err(error);
                        };
                        return Ok(Update::Refreshed(Box::new(current), Some(error)));
                    }
                }
            } else {
                engine::drive(dir, &id, cancel, continuous, report)?
            };
            Ok(Update::Run(Box::new(run)))
        })?;
        self.page = Page::Run;
        Ok(())
    }
}
