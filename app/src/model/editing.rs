//! Project model discovery and evidence-based comparisons for Studio drafts.
use super::{Model, Page, Update, studio::Design};
use anyhow::{Context, Result, ensure};
use orbita_app::engine::workflows::{self, HistoryEvent};
use serde_json::Value;
use std::collections::BTreeMap;

use orbita_app::engine::provider;

#[derive(Default)]
pub struct State {
    pub models: BTreeMap<String, String>,
    pub catalog: Option<provider::Catalog>,
    // The project may have a different Pi profile from the global settings panel.
    project: Option<RoleModels>,
    pub provider_filter: Option<String>,
    pub pending_model: Option<String>,
    pub provider_status: String,
    pub open: bool,
    pub events: Vec<HistoryEvent>,
    pub report: Option<Value>,
    selected: Option<usize>,
    proposal: Option<Design>,
    key: String,
}

#[derive(Clone, Debug)]
pub enum Command {
    Discover,
    Models,
    ConfigureProject(std::path::PathBuf),
    Bind { selector: String, revision: String },
    History,
    Compare(usize),
    Back,
    Apply,
}

pub enum Response {
    Catalog(Result<provider::Catalog, String>),
    Models(RoleModels),
    History(Vec<HistoryEvent>),
    Compared(Value),
    Applied,
}

fn add_capabilities(models: &mut BTreeMap<String, String>, catalog: &provider::Catalog) {
    for (model, levels) in catalog {
        let description = if levels.is_empty() || levels == &["off"] {
            "不支持思考强度调节".into()
        } else {
            format!("思考强度 · {}", levels.join(" / "))
        };
        models.insert(model.clone(), description);
    }
}

pub struct RoleModels {
    choices: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    catalog: provider::Catalog,
    status: String,
    revision: Option<String>,
    inherited: BTreeMap<String, String>,
    unbound: provider::Catalog,
}

fn project_models(
    mut choices: BTreeMap<String, String>,
    project: provider::ProjectCatalog,
    bound: Option<&str>,
) -> Response {
    let provider::ProjectCatalog {
        profiles,
        discovered,
        revision,
    } = project;
    let mut unbound = provider::Catalog::new();
    let mut inherited = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for (name, profile) in profiles.as_object().into_iter().flatten() {
        let selector = profile["model"].as_str().unwrap_or_default();
        if !selector.is_empty() {
            choices
                .entry(selector.to_owned())
                .or_insert_with(|| "项目模型".into());
            aliases.insert(name.clone(), selector.to_owned());
        }
        let effort = profile["thinking"].as_str().unwrap_or_default();
        inherited.insert(name.clone(), effort.to_owned());
        if !selector.is_empty() && (name == "default" || !inherited.contains_key(selector)) {
            inherited.insert(selector.to_owned(), effort.to_owned());
        }
        choices.insert(name.clone(), format!("{selector}  {effort}"));
    }
    let (catalog, mut status) = match discovered {
        Ok(catalog) if catalog.is_empty() => (
            catalog,
            "未找到可用模型，请在 Pi 中运行 /login 后重试。".into(),
        ),
        Ok(catalog) => {
            // The runtime requires a project profile for every explicit role model.
            let (available, others): (provider::Catalog, _) = catalog
                .into_iter()
                .partition(|(id, _)| aliases.values().any(|model| model == id));
            unbound = others;
            add_capabilities(&mut choices, &available);
            let count = available.len();
            (
                available,
                format!("项目配置中有 {count} 个模型可用，凭据将在请求时验证。"),
            )
        }
        Err(error) => (provider::Catalog::new(), error.to_string()),
    };
    if revision.is_none() {
        status = "请先创建 .loop.toml，再重新读取项目模型。".into();
    } else if let Some(id) = bound {
        status = format!("已授权 {id}，请在角色中选择。{status}");
    }
    Response::Models(RoleModels {
        inherited,
        unbound,
        revision,
        choices,
        aliases,
        catalog,
        status,
    })
}

impl State {
    pub fn unbound_models(&self) -> Option<&provider::Catalog> {
        self.project.as_ref().map(|p| &p.unbound)
    }

    pub fn binding_command(&self) -> Option<Command> {
        Some(Command::Bind {
            selector: self.pending_model.clone()?,
            revision: self.project.as_ref()?.revision.clone()?,
        })
    }

    pub fn missing_configuration(&self) -> bool {
        self.project.as_ref().is_some_and(|p| p.revision.is_none())
    }

    pub fn authorized_catalog(&self) -> Option<&provider::Catalog> {
        self.project.as_ref().map(|p| &p.catalog)
    }

    pub fn role_catalog(&self) -> Option<&provider::Catalog> {
        self.authorized_catalog().or(self.catalog.as_ref())
    }

    pub fn inheritance_warning(&self, selector: &str) -> Option<String> {
        let project = self.project.as_ref()?;
        let (profile, levels) = if let Some(levels) = project.unbound.get(selector) {
            ("implement", levels)
        } else {
            let key = if selector.is_empty() {
                "default"
            } else {
                selector
            };
            let id = project.aliases.get(key).map_or(key, String::as_str);
            (key, project.catalog.get(id)?)
        };
        let effort = project.inherited.get(profile)?;
        if effort.is_empty() || levels.contains(effort) {
            return None;
        }
        let action = if levels.is_empty() {
            "请改选其他模型。".to_owned()
        } else {
            format!(
                "保存角色前，请在「思考强度」中明确选择 {}，或改选其他模型。",
                levels.join(" / ")
            )
        };
        Some(format!("该模型不支持项目继承的思考强度 {effort}。{action}"))
    }

    pub fn role_levels(&self, selection: &str) -> &[String] {
        let key = if selection.is_empty() {
            "default"
        } else {
            selection
        };
        let id = self
            .project
            .as_ref()
            .and_then(|p| p.aliases.get(key))
            .map_or(key, String::as_str);
        self.role_catalog()
            .and_then(|c| c.get(id))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn role_status(&self) -> &str {
        self.project
            .as_ref()
            .map_or(&self.provider_status, |p| &p.status)
    }
}

impl Model {
    pub(super) fn editing_command(&mut self, command: Command) -> Result<()> {
        use Command::*;
        // Inline edits are outside the proposal. Apply commits the workflow
        // file in the worker, before Studio saves the accompanying metadata.
        if matches!(command, History | Compare(_) | Apply) {
            ensure!(
                self.studio.prose.inline.is_none(),
                "请先在规则手稿中应用或取消当前编辑。"
            );
        }
        match command {
            Discover => self.discover_providers(),
            Models => self.choose_model(None),
            ConfigureProject(project) => {
                ensure!(
                    self.library.project() == Some(project.as_path()),
                    "项目已切换，请重新读取项目模型。"
                );
                self.perform(super::Action::Configure)
            }
            Bind { selector, revision } => {
                let project = self
                    .editing
                    .project
                    .as_ref()
                    .context("请先读取项目模型。")?;
                ensure!(project.unbound.contains_key(&selector), "请重新选择模型。");
                ensure!(
                    project.revision.as_ref() == Some(&revision)
                        && self.editing.pending_model.as_ref() == Some(&selector),
                    "项目或模型已更改，请重新选择。"
                );
                self.choose_model(Some((revision, selector)))
            }
            History => self.load_edit_history(),
            Compare(index) => {
                self.editing.report = None;
                self.editing.selected = Some(index);
                self.compare(None)
            }
            Back => {
                if self.editing.report.take().is_none() {
                    self.editing = State::default();
                }
                Ok(())
            }
            Apply => {
                let report = self.editing.report.clone().context("请先对比改动。")?;
                self.compare(Some(report))
            }
        }
    }

    // First-use setup is global and must also work before a project exists.
    fn discover_providers(&mut self) -> Result<()> {
        ensure!(self.busy().is_none(), "请等待当前操作完成。");
        self.editing.catalog = None;
        self.spawn_worker("读取模型", super::JobKind::Plain, || {
            let catalog = provider::catalog().map_err(|e| e.to_string());
            Ok(Update::Editing(Box::new(Response::Catalog(catalog))))
        })?;
        self.editing.provider_status = "正在读取本机 Pi 配置…".into();
        Ok(())
    }

    fn choose_model(&mut self, binding: Option<(String, String)>) -> Result<()> {
        self.editing.provider_filter = None;
        self.editing.pending_model = None;
        let mut models = BTreeMap::new();
        if self.library.project().is_none() {
            ensure!(binding.is_none(), "请先选择项目。");
            let design = self.studio.design()?;
            models.extend(
                design
                    .ids()
                    .iter()
                    .filter_map(|id| design.role(id)["model"].as_str())
                    .filter(|model| !model.is_empty())
                    .map(|model| (model.to_owned(), "工作流中使用的模型".to_owned())),
            );
            models.insert(String::new(), "继承项目设置".into());
            if let Some(catalog) = &self.editing.catalog {
                add_capabilities(&mut models, catalog);
            }
            self.editing.models = models;
            return Ok(());
        }
        self.editing.models.clear();
        self.spawn("读取项目模型", move |repo| {
            let project = match &binding {
                Some((revision, selector)) => {
                    provider::bind_project_model(repo, revision, selector)?
                }
                None => provider::project_catalog(repo)?,
            };
            Ok(Update::Editing(Box::new(project_models(
                models,
                project,
                binding.as_ref().map(|(_, model)| model.as_str()),
            ))))
        })
    }

    fn load_edit_history(&mut self) -> Result<()> {
        ensure!(
            self.page == Page::Studio && !self.studio.overlay(),
            "请先完成当前编辑。"
        );
        let key = self
            .studio
            .key()
            .context("请先保存工作流模板。")?
            .to_owned();
        let path = self.library.path_for(&key)?;
        let proposal = self.studio.design()?.clone();
        proposal.validate()?;
        self.editing = State {
            key: key.clone(),
            proposal: Some(proposal),
            ..Default::default()
        };
        self.spawn("读取项目 Hook 记录", move |repo| {
            let events = workflows::history(repo, &path)?;
            Ok(Update::Editing(Box::new(Response::History(events))))
        })
    }

    fn compare(&mut self, report: Option<Value>) -> Result<()> {
        let draft = self.studio.design()?;
        ensure!(
            self.page == Page::Studio
                && self.editing.open
                && !self.studio.overlay()
                && self.studio.key() == Some(self.editing.key.as_str())
                && Some(draft) == self.editing.proposal.as_ref(),
            "草稿已更改，请重新对比。"
        );
        let event = self
            .editing
            .selected
            .and_then(|index| self.editing.events.get(index))
            .context("请选择历史事件。")?
            .clone();
        let proposal = draft.validate()?;
        let path = self.library.path_for(&self.editing.key)?;
        if report.is_some() {
            ensure!(event.same_definition, "模板已更改，请重新对比。");
        }
        let label = if report.is_some() {
            "采纳改动"
        } else {
            "对比历史事件"
        };
        self.spawn(label, move |repo| {
            let result = proposal.improve(repo, &path, &event, report.as_ref())?;
            let response = if result["applied"] == true {
                Response::Applied
            } else {
                Response::Compared(result)
            };
            Ok(Update::Editing(Box::new(response)))
        })
    }

    pub(super) fn editing_response(&mut self, response: Response) -> Result<()> {
        match response {
            Response::Catalog(result) => {
                self.editing.provider_status = match result {
                    Ok(catalog) if catalog.is_empty() => {
                        "未发现可用模型。请在 Pi 中输入 /login 配置凭据后重新检测。".into()
                    }
                    Ok(catalog) => {
                        let count = catalog.len();
                        self.editing.catalog = Some(catalog);
                        format!("Pi 列出 {count} 个模型。尚未联网验证凭据。")
                    }
                    Err(message) => message,
                };
                self.notice.clone_from(&self.editing.provider_status);
            }
            Response::Models(mut project) => {
                self.editing.models = std::mem::take(&mut project.choices);
                self.notice.clone_from(&project.status);
                self.editing.project = Some(project);
            }
            Response::History(events) => {
                self.editing.events = events;
                self.editing.open = true;
            }
            Response::Compared(report) => self.editing.report = Some(report),
            Response::Applied => {
                self.library.select(&self.editing.key)?;
                self.editing = State::default();
                self.finish_comparison()?;
                self.notice = "已采纳改动，供新任务使用".into();
            }
        }
        Ok(())
    }
}
