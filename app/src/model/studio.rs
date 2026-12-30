//! One editable definition shared by the four Studio views.
mod graph;
pub mod inspector;
pub mod prose;
pub mod rules;

use super::{Key, Model, Page};
use anyhow::{Context, Result, ensure};
pub use orbita_app::engine::workflows::reference_spans;
use orbita_app::engine::workflows::{Hook, Workflow, delivery_issue};
use serde_json::{Value, json};
use std::collections::HashMap;

pub const GOAL: Key = Key::Studio(0);
pub const RENAME: Key = Key::Studio(1);
pub const BRIEF: Key = Key::Studio(2);
const PLAN_SYNC_PRESET: &str =
    "修复登录问题，交付代码前跑测试并独立复核。更新计划后异步通知 GitHub。";
pub const PRESETS: [&str; 3] = [
    "写一份兼容性报告。需要查证时由调研员请检索员查公开资料，返回前核验引用，交付前独立复核。",
    PLAN_SYNC_PRESET,
    "整理这周的发布说明，说明变更和已知限制。请一位同伴独立复核。",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Graph,
    Manuscript,
    Lanes,
    Roundtable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dialog {
    #[default]
    None,
    Kind,
    Rename,
    Brief,
    Trials,
}

#[derive(Clone, Debug)]
pub enum Command {
    Home,
    NewReply,
    TeamGoal {
        raw: Value,
        source: String,
        code: bool,
    },
    LibraryDraft {
        raw: Value,
        append: bool,
    },
    ReuseHook {
        role: String,
        hook: orbita::workflow::library::Hook,
    },
    RoleTools(Option<Value>),
    Resume,
    Restore(usize),
    View(View),
    Preset(usize),
    ClearGoal,
    Generate,
    GenerateKind(bool),
    Manual,
    Save,
    Duplicate,
    Copy(String),
    Open(String),
    OpenRecording {
        task: String,
        key: String,
    },
    Undo,
    Redo,
    Rename,
    Brief,
    ResetBrief,
    Trials,
    Launch,
    Dismiss,
    Apply,
    Inspector(inspector::Command),
    Rules(rules::Command),
    Prose(prose::Command),
    Role(String),
    Search(String),
    Add,
    Connect(String),
    Call(String, String),
    Delivery,
    Hooks(Option<String>),
    Hook(Hook),
    Preview,
    Revise,
    ReviseRole(String),
    ReviseCall(String, String),
}

#[derive(Default)]
pub struct State {
    pub view: View,
    pub dialog: Dialog,
    pub draft: Option<Design>,
    pub inspector: inspector::State,
    pub rules: rules::State,
    pub prose: prose::State,
    pub show_library_hooks: bool,
    key: Option<String>,
    saved: Option<Design>,
    undo: Vec<Design>,
    redo: Vec<Design>,
    parked: Vec<State>,
    fields: HashMap<Key, String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Design {
    pub raw: Value,
    pub brief: String,
    pub original: String,
    pub faces: HashMap<String, usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub hook: Option<Hook>,
}

impl State {
    pub fn design(&self) -> Result<&Design> {
        self.draft.as_ref().context("请先打开一份草稿。")
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    // Opening a copy restores a pending draft for that key. Don't present a
    // divergent draft as the source of a historical run, or discard its edits.
    pub fn can_reopen_recording(&self, key: &str, definition: &Value) -> bool {
        std::iter::once(self)
            .chain(&self.parked)
            .filter(|state| state.key() == Some(key))
            .all(|state| {
                !(state.dirty() || state.overlay())
                    || state
                        .draft
                        .as_ref()
                        .is_some_and(|draft| draft.raw == *definition)
            })
    }

    pub fn dirty(&self) -> bool {
        self.draft.is_some() && (self.draft != self.saved || self.prose.inline.is_some())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn overlay(&self) -> bool {
        self.dialog != Dialog::None
            || self.inspector.open()
            || self.rules.open()
            || self.prose.open()
    }

    pub fn issue(&self) -> Option<String> {
        self.draft.as_ref()?.issue()
    }

    pub fn commit(&mut self, next: Design) {
        if let Some(current) = &self.draft {
            if current == &next {
                return;
            }
            self.undo.push(current.clone());
        }
        self.prose.design_changed(&next);
        self.draft = Some(next);
        self.redo.clear();
    }

    pub fn can_resume(&self) -> bool {
        !self.parked.is_empty()
    }

    pub(super) fn detach(&mut self, key: &str) {
        self.parked.retain_mut(|s| {
            s.detach(key);
            s.draft.is_some()
        });
        if self.key() == Some(key) {
            if self.dirty() || self.overlay() {
                // Deleting a saved copy cannot discard work still being edited.
                self.key = None;
                self.saved = None;
            } else {
                *self = Self {
                    view: self.view,
                    parked: std::mem::take(&mut self.parked),
                    ..Default::default()
                };
            }
        }
    }

    pub fn parked(&self) -> Vec<(usize, String)> {
        self.parked
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, s)| s.unsaved())
            .filter_map(|(index, s)| Some((index, s.draft.as_ref()?.name().to_owned())))
            .collect()
    }
}

const ORBIT_LEAD: &str =
    "Coordinate @research, @engineer and @qa when needed. Ask the user to resolve conflicts.";

impl Design {
    pub fn new(raw: Value) -> Self {
        Self {
            raw,
            ..Default::default()
        }
    }

    pub fn name(&self) -> &str {
        self.raw["name"].as_str().unwrap_or_default()
    }
    pub fn entry(&self) -> &str {
        self.raw["entry"].as_str().unwrap_or_default()
    }
    pub fn role(&self, id: &str) -> &Value {
        &self.raw["roles"][id]
    }

    pub fn label<'a>(&'a self, id: &'a str) -> &'a str {
        self.role(id)["name"].as_str().unwrap_or(id)
    }

    /// Summaries are presentation only. The editor always gets the exact raw
    /// value, including when a user has customized a starter.
    pub fn caption(&self, id: &str) -> &str {
        let role = self.role(id);
        let text = role["description"].as_str().unwrap_or_default();
        match text {
            "拆解需求，协调实现、测试和独立复核。" if role["prompt"] == ORBIT_LEAD => {
                "协调实现、调查与验收"
            }
            "Organize the material and deliver a supported document." => "组织内容并提交文稿",
            "Implement the requested changes and verify them." => "负责实现与验证改动",
            "Investigate uncertain claims and check the evidence." => "需要补充依据或核实资料时",
            "Independently verify the document and its sources." => "独立核对交付内容和依据",
            "Independently check the changes and test evidence." => "独立检查改动与测试证据",
            "Verify public evidence with independent web searches." | "" if self.is_web(id) => {
                if inspector::cited(role) {
                    "只传公开问题，返回前核验引用"
                } else {
                    "只传公开问题"
                }
            }
            "" => "点此补充选人说明",
            _ => text,
        }
    }

    pub fn prompt_summary(&self, id: &str) -> &str {
        let prompt = self.role(id)["prompt"].as_str().unwrap_or_default();
        match inspector::split_prompt(prompt).0 {
            ORBIT_LEAD => "负责协调实现、调查与验收。冲突先问我。",
            "Plan offline album sync with @engineer and @qa. Ask the user before resolving conflicts." => {
                "按需协调离线相册同步的实现与验证，遇到冲突先问我。"
            }
            "Use the task brief to organize the available material. Distinguish facts from inferences, cite the evidence and submit the document for review." => {
                "根据本次简报整理材料，区分事实与推断，提交文稿并注明依据。"
            }
            "Inspect the project and the task brief. Implement the smallest complete change. Submit the candidate changes, test evidence and any remaining risks for independent review." => {
                "根据本次简报检查项目，完成必要改动，提交变更说明和测试证据。"
            }
            "Investigate the question. Distinguish verified findings from gaps in the evidence and cite your sources." => {
                "查证疑点，区分已核实的结论与尚缺的证据，附来源。"
            }
            "Research only the standalone public question. Return verified findings and HTTPS links from this search. Do not use private information." => {
                "只搜索公开问题。返回本轮查到的 HTTPS 来源、相关结论与局限。"
            }
            "Independently compare the candidate document with the brief and source evidence. Check for omissions and counterexamples. Return passed and feedback, requesting revision if evidence is missing." => {
                "独立核对候选文稿、原始要求和依据，标明缺项并退回修订。"
            }
            "Independently compare the actual diff, baseline and test results with the requirements. Reject unsupported changes and give actionable feedback. Return passed and feedback." => {
                "逐项核对需求、代码差异和测试结果，证据不足时退修。"
            }
            body => body,
        }
    }

    pub fn face(&self, id: &str) -> usize {
        self.faces
            .get(id)
            .copied()
            .filter(|i| *i < crate::avatars::COUNT)
            .unwrap_or_else(|| {
                self.ids().iter().position(|r| r == id).unwrap_or(0) % crate::avatars::COUNT
            })
    }

    pub fn code(&self) -> bool {
        orbita::workflow::delivery_mode(&self.raw).is_ok_and(|mode| mode.is_development())
    }

    pub fn is_web(&self, id: &str) -> bool {
        orbita::workflow::roles::uses_native_search(self.role(id))
    }

    pub fn github(&self) -> bool {
        self.hooks().iter().any(|h| h.handler == "github_sync")
    }

    pub fn external_effects(&self) -> Option<&'static str> {
        let web = self.raw["roles"].as_object().is_some_and(|roles| {
            roles
                .values()
                .any(orbita::workflow::roles::uses_native_search)
        });
        match (web, self.github()) {
            (true, true) => {
                Some("web_search 会发送公开问题。GitHub 规则命中时可登记外发，由编辑器渠道同步。")
            }
            (true, false) => Some("通过 web_search 发送独立公开问题，不附本地资料。"),
            (false, true) => Some("GitHub 规则命中时可登记外发，由编辑器渠道同步。"),
            (false, false) => None,
        }
    }

    fn append_library_rule(&mut self, role: Option<&str>, event: &str, rule: Value) -> Result<()> {
        let owner = match role {
            Some(id) => self.raw["roles"]
                .get_mut(id)
                .context("草稿中没有该角色。")?,
            None => &mut self.raw,
        };
        let rules = &mut owner["hooks"][event];
        if rules.is_null() {
            *rules = json!([]);
        }
        let rules = rules.as_array_mut().context("Hook 必须是列表。")?;
        if !rules.contains(&rule) {
            rules.push(rule);
        }
        Ok(())
    }

    fn check_library_hooks(&self, previous: Option<&Design>) -> Result<Workflow> {
        let flow = self.validate().context("请核对角色和 Hook 依赖。@ 引用、复核人及接收人须使用草稿中已有的角色 ID，同名角色无法替代。")?;
        let mut named = HashMap::new();
        for hook in &flow.hooks {
            let rule = rules::raw(self, hook);
            let imported = previous.is_none_or(|d| rules::raw(d, hook) != rule);
            rules::check_activation(self, hook)?;
            if imported {
                ensure!(
                    hook.handler != "collect_citations" || self.is_web(&hook.role),
                    "核验引用需要先启用角色的公开检索。"
                );
                ensure!(
                    hook.event.name() != "before_workflow" || hook.handler != "sample",
                    "工作流开始前没有可用于采样的会话。"
                );
            }
            if let Some(name) = rule["name"].as_str() {
                let variants = named.entry(name).or_insert_with(Vec::new);
                variants.push((hook.event, rule, imported));
            }
        }
        for (name, variants) in named {
            if let Some(&(event, rule, _)) = variants.iter().find(|v| v.2) {
                ensure!(
                    variants.iter().all(|v| v.0 == event && v.1 == rule),
                    "同名 Hook「{name}」的事件或内容不同。请先重命名，避免合并为同一规则。"
                );
            }
        }
        Ok(flow)
    }

    pub(crate) fn validate(&self) -> Result<Workflow> {
        Workflow::from_text(&self.raw.to_string())
            .map_err(|e| anyhow::anyhow!("请检查工作流定义 · {e:#}"))
    }

    pub fn issue(&self) -> Option<String> {
        match self.validate() {
            Ok(flow) => delivery_issue(&flow),
            Err(error) => Some(error.to_string()),
        }
    }
}

pub fn directive_label(text: &str) -> &str {
    match text {
        "public sources need verification" => "需要核实公开来源时",
        "the evidence needs verification" => "需要补充依据时",
        "the available information is insufficient" => "资料不足时",
        "specialist input is needed" => "需要专业意见时",
        "findings, evidence and open questions" => "结论、依据和疑点",
        "verified findings and source links from this search" => "核实的结论和本轮来源链接",
        "the outcome and supporting evidence" => "处理结果与依据",
        inspector::PUBLIC => "仅限公开问题",
        "the question and necessary context" => "相关问题和必要材料",
        _ => text,
    }
}

pub fn entry_template(code: bool) -> Value {
    if code {
        json!({"name":"开发工程师", "description":"Implement the requested changes and verify them.",
            "prompt":"Inspect the project and the task brief. Implement the smallest complete change. Submit the candidate changes, test evidence and any remaining risks for independent review."})
    } else {
        json!({"name":"撰写人", "description":"Organize the material and deliver a supported document.",
            "prompt":"Use the task brief to organize the available material. Distinguish facts from inferences, cite the evidence and submit the document for review."})
    }
}

fn research_template() -> Value {
    json!({
        "name":"调研员","description":"Investigate uncertain claims and check the evidence.",
        "prompt":"Investigate the question. Distinguish verified findings from gaps in the evidence and cite your sources."
    })
}

pub fn review_template(code: bool) -> Value {
    if code {
        json!({"name":"代码复核员","description":"Independently check the changes and test evidence.",
            "prompt":"Independently compare the actual diff, baseline and test results with the requirements. Reject unsupported changes and give actionable feedback. Return passed and feedback."})
    } else {
        json!({"name":"独立复核人","description":"Independently verify the document and its sources.",
            "prompt":"Independently compare the candidate document with the brief and source evidence. Check for omissions and counterexamples. Return passed and feedback, requesting revision if evidence is missing."})
    }
}

pub(crate) fn demo_designs() -> Result<[Design; 2]> {
    let example = |text: &str| -> Result<Design> {
        let (design, _) = compose(text.to_owned(), None)?.context("无法生成演示工作流。")?;
        Ok(design)
    };
    Ok([example(PRESETS[0])?, example(PRESETS[1])?])
}

pub(crate) fn compose(
    text: String,
    choice: Option<bool>,
) -> Result<Option<(Design, Option<&'static str>)>> {
    use orbita_app::engine::workflows::recipe::Plan;
    ensure!(!text.trim().is_empty(), "请先描述这次要完成的事。");
    let preset = PRESETS.iter().position(|goal| *goal == text);
    let Some(code) = choice.or(preset.map(|index| index == 1)) else {
        return Ok(None);
    };
    let plan = Plan::for_goal(&text);
    let entry = if code { "developer" } else { "writer" };
    let mut raw = json!({"name":plan.name(&text,code),"entry":entry,"roles":{(entry):entry_template(code)},"hooks":{}});
    let mut faces = HashMap::from([(entry.to_owned(), if code { 7 } else { 6 })]);
    let append = |parent: &mut Value, line: String| {
        parent["prompt"] = json!(format!(
            "{}\n{}",
            parent["prompt"].as_str().unwrap_or_default(),
            line
        ));
    };
    // Only a newly composed two-step search gets this scope. Imported and
    // previously saved definitions keep their own delegation policy.
    let layered_search = plan.research && plan.public;
    let roles = &mut raw["roles"];
    if plan.research {
        roles["research"] = research_template();
        faces.insert("research".into(), 113);
        append(
            &mut roles[entry],
            inspector::directive(
                "research",
                "the evidence needs verification",
                "findings, evidence and open questions",
                "the question and necessary context",
            ),
        );
    }
    if plan.public {
        roles["web"] = json!({
            "name":"公开检索员","description":"Verify public evidence with independent web searches.",
            "prompt":"Research only the standalone public question. Return verified findings and HTTPS links from this search. Do not use private information.",
            "web_search":true
        });
        faces.insert("web".into(), 51);
        if plan.citations {
            let mut citations = json!({"handler":"collect_citations"});
            if layered_search {
                citations["name"] = json!("检索结果引用核验");
            }
            roles["web"]["hooks"]["after_agent"] = json!([citations]);
        }
        let from = if plan.research { "research" } else { entry };
        append(
            &mut roles[from],
            inspector::directive(
                "web",
                "public sources need verification",
                "verified findings and source links from this search",
                inspector::PUBLIC,
            ),
        );
    }
    if layered_search {
        roles[entry]["delegates"] = json!(["research"]);
        roles["research"]["delegates"] = json!(["web"]);
        roles["web"]["delegates"] = json!([]);
    }
    let mut steps = Vec::new();
    if code {
        steps.push(json!({"handler":"run_checks"}));
    }
    if plan.review {
        roles["review"] = review_template(code);
        faces.insert("review".into(), 16);
        let mut review = json!({"handler":"agent:review"});
        if layered_search {
            roles["review"]["delegates"] = json!([]);
            review["name"] = json!("交付独立复核");
        }
        steps.push(review);
    }
    if !steps.is_empty() {
        roles[entry]["hooks"]["after_agent"] = Value::Array(steps);
    }
    if text == PLAN_SYNC_PRESET {
        roles[entry]["hooks"]["after_tool"] =
            json!([{"tool":"update_plan","handler":"github_sync","async":true}]);
    }
    if plan.handoff {
        raw["hooks"]["after_workflow"] = json!([{"handler":"offer_handoff"}]);
    }
    let mut draft = Design::new(raw);
    draft.faces = faces;
    draft.brief = text.clone();
    draft.original = text;
    draft.validate()?;
    Ok(Some((draft, plan.limitation)))
}

impl State {
    fn history(&mut self, undo: bool) -> Result<()> {
        ensure!(!self.overlay(), "请先完成或关闭当前编辑。");
        let (src, dest) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let next = src.pop().context("没有可恢复的修改。")?;
        self.prose.design_changed(&next);
        if let Some(previous) = self.draft.replace(next) {
            dest.push(previous);
        }
        Ok(())
    }

    pub(super) fn unsaved(&self) -> bool {
        self.dirty()
            || self.overlay()
            || self
                .fields
                .get(&prose::INPUT)
                .is_some_and(|v| !v.is_empty())
            || self.parked.iter().any(Self::unsaved)
    }

    pub(super) fn saved_goal(&self, goal: &str) -> bool {
        self.saved.as_ref().is_some_and(|d| d.original == goal)
            || self.parked.iter().any(|s| s.saved_goal(goal))
    }
}

impl Model {
    /// Retain the history, view state and editor field values for each open
    /// draft. The home composer is intentionally shared across switches.
    fn switch_studio(&mut self, mut next: State) -> Result<()> {
        self.editing = Default::default();
        let mut current = std::mem::take(&mut self.studio);
        next.parked = std::mem::take(&mut current.parked);
        self.inputs.retain(|&key, value| {
            if matches!(key, Key::Studio(i) if i != 0) {
                current.fields.insert(key, value.clone());
                false
            } else {
                true
            }
        });
        self.inputs.extend(std::mem::take(&mut next.fields));
        if current.draft.is_some() {
            if !matches!(current.dialog, Dialog::Rename | Dialog::Brief) {
                current.dialog = Dialog::None;
            }
            next.parked.push(current);
        }
        self.studio = next;
        self.go(Page::Studio)
    }

    fn fresh_studio(&mut self, mut draft: Design) -> Result<()> {
        let title = draft.name().to_owned();
        let choices = self.library.choices();
        let mut index = 2;
        while choices.iter().any(|(_, name)| *name == draft.name()) {
            draft.raw["name"] = json!(format!("{title} {index}"));
            index += 1;
        }
        self.switch_studio(State {
            view: self.studio.view,
            draft: Some(draft),
            ..Default::default()
        })
    }

    pub(crate) fn studio_template(&mut self, raw: Value, original: String) -> Result<()> {
        let flow = Workflow::from_text(&raw.to_string())?;
        let mut draft = Design::new(flow.definition().clone());
        draft.brief = original.clone();
        draft.original = original;
        for role in flow.roles {
            draft.faces.insert(
                role.id,
                crate::avatars::pick(draft.faces.values().copied(), None),
            );
        }
        self.fresh_studio(draft)
    }

    fn add_library_draft(&mut self, raw: Value, append: bool) -> Result<()> {
        if !append {
            let draft = Design::new(raw);
            draft.check_library_hooks(None)?;
            return self.studio_template(draft.raw, String::new());
        }
        let mut draft = self.editable_library_target()?;
        for (id, role) in raw["roles"].as_object().context("没有可加入的角色。")? {
            if let Some(existing) = draft.raw["roles"].get(id) {
                ensure!(
                    existing == role,
                    "草稿中的「{}」与库中角色 @{id} 内容不同。请另起工作流，或先处理 ID 冲突。",
                    draft.label(id)
                );
                continue;
            }
            draft.faces.insert(
                id.clone(),
                crate::avatars::pick(draft.faces.values().copied(), None),
            );
            draft.raw["roles"][id] = role.clone();
        }
        if let Some(events) = raw["hooks"].as_object() {
            for (event, rules) in events {
                for rule in rules.as_array().context("工作流 Hook 必须是列表。")? {
                    draft.append_library_rule(None, event, rule.clone())?;
                }
            }
        }
        ensure!(&draft != self.studio.design()?, "所选内容已在当前草稿中。");
        draft.check_library_hooks(self.studio.draft.as_ref())?;
        self.studio.commit(draft);
        self.go(Page::Studio)?;
        self.notice = "已加入草稿，可撤销。保存后才会更新工作流。".into();
        Ok(())
    }

    fn editable_library_target(&self) -> Result<Design> {
        ensure!(
            !self.studio.overlay() && self.studio.prose.inline.is_none(),
            "请先完成或取消当前工作流编辑。"
        );
        let draft = self.studio.design()?;
        ensure!(
            draft.raw["outcome"] != "reply",
            "仅回复不能增加角色或 Hook。请另起工作流继续编排。"
        );
        Ok(draft.clone())
    }

    fn team_goal(&mut self, raw: Value, source: String, code: bool) -> Result<()> {
        let goal = self.value(GOAL).to_owned();
        ensure!(!goal.trim().is_empty(), "请先描述这次要完成的事。");
        let mut draft = Design::new(raw);
        let flow = draft.check_library_hooks(None)?;
        let entry = draft.entry().to_owned();
        let reviewer = flow.final_reviewer();
        let experts: Vec<_> = flow
            .roles
            .iter()
            .filter(|role| role.id != entry && Some(role.id.as_str()) != reviewer)
            .map(|role| draft.label(&role.id))
            .collect();
        let has_checks = draft.code();
        ensure!(
            code || !has_checks,
            "该团队已配置项目检查，请选择「含代码」以保留检查。"
        );
        let tools = draft.role(&entry).get("tools");
        let allowed = |name| orbita::workflow::capabilities::allowed(tools, name);
        let delegate = allowed("delegate_task");
        let mut notes = Vec::new();
        let can_modify = ["write", "edit", "bash"].into_iter().any(allowed);
        if !can_modify {
            notes.push(if delegate {
                "入口无法直接修改文件。如需写入，请核对受派角色的工具和项目权限。".into()
            } else {
                "入口未选 write、edit、bash 或 delegate_task，无法直接修改文件或委派。请核对入口的可选能力。".into()
            });
        }
        notes.push(format!(
            "来自团队「{source}」的独立副本，修改不会同步回团队。"
        ));
        if !experts.is_empty() {
            if delegate {
                notes.push(format!(
                    "其他团队成员有{}，入口可按需选择，不会自动派单。",
                    experts.join("、")
                ));
            } else if can_modify {
                notes.push(
                    "入口无法主动委派。请编辑入口角色，在「可选能力」中选择 delegate_task。".into(),
                );
            }
        }
        if code && !has_checks {
            let steps = &mut draft.raw["roles"][&entry]["hooks"]["after_agent"];
            if steps.is_null() {
                *steps = json!([]);
            }
            let hooks = steps.as_array_mut().context("入口交付规则应为列表。")?;
            let index = hooks.len() - usize::from(reviewer.is_some());
            hooks.insert(index, json!({"handler":"run_checks"}));
            notes.push("已在入口交付前添加项目检查。".into());
        }
        self.studio_template(draft.raw, goal)?;
        if let Some(message) = self.studio.issue() {
            notes.push(message);
            self.inspector_command(inspector::Command::Delivery)?;
        }
        self.notice = notes.join(" ");
        Ok(())
    }

    fn generate_local_studio(&mut self, choice: Option<bool>) -> Result<()> {
        ensure!(
            choice.is_none() || self.studio.dialog == Dialog::Kind,
            "交付选择已变化，请重新生成草稿。"
        );
        let Some((draft, limitation)) = compose(self.value(GOAL).into(), choice)? else {
            self.studio.dialog = Dialog::Kind;
            return self.go(Page::Studio);
        };
        self.fresh_studio(draft)?;
        if let Some(message) = limitation {
            self.notice = message.to_owned();
        }
        Ok(())
    }

    fn duplicate_studio(&mut self, mut draft: Design, current: bool) -> Result<()> {
        let title = if current
            && self.studio.dialog == Dialog::Rename
            && !self.value(RENAME).trim().is_empty()
        {
            self.value(RENAME).trim()
        } else {
            draft.name()
        };
        draft.raw["name"] = json!(format!("{title} · 副本"));
        draft.original.clear();
        draft.brief.clear();
        self.fresh_studio(draft)?;
        self.notice = "已创建独立草稿，原模板保持不变".into();
        Ok(())
    }

    fn restore_studio(&mut self, index: usize) -> Result<()> {
        let state = self.studio.parked.get(index).context("未找到这份草稿。")?;
        if let Some(key) = state.key() {
            self.library.select(key)?;
            self.launch.invalidate();
        }
        let next = self.studio.parked.remove(index);
        self.switch_studio(next)
    }

    pub(super) fn open_studio_selection(&mut self) -> Result<()> {
        let key = self
            .library
            .active()
            .context("请先选择工作流。")?
            .to_owned();
        let draft = self.library.selected_design()?;
        if self.studio.key() == Some(&key) {
            if self.studio.dirty()
                || self.studio.overlay()
                || self.studio.saved.as_ref() == Some(&draft)
            {
                return self.go(Page::Studio);
            }
            self.studio.draft = None;
        }
        if let Some(index) = self
            .studio
            .parked
            .iter()
            .position(|s| s.key() == Some(&key))
        {
            let saved = self.studio.parked.remove(index);
            if saved.unsaved() || saved.saved.as_ref() == Some(&draft) {
                return self.switch_studio(saved);
            }
        }
        self.switch_studio(State {
            view: self.studio.view,
            key: Some(key),
            saved: Some(draft.clone()),
            draft: Some(draft),
            ..Default::default()
        })
    }

    // The engine has already committed the reviewed definition atomically.
    // Refresh the baseline before publishing its Studio metadata.
    pub(super) fn finish_comparison(&mut self) -> Result<()> {
        let published = self.library.selected_design()?;
        ensure!(
            published.raw == self.studio.design()?.raw
                && self.library.active() == self.studio.key(),
            "原副本已更改，请重新打开。"
        );
        self.studio.saved = Some(published);
        self.save_studio()
    }

    fn save_studio(&mut self) -> Result<()> {
        ensure!(
            self.studio.prose.inline.is_none(),
            "请先在规则手稿中应用或取消当前编辑。"
        );
        ensure!(!self.studio.overlay(), "请先完成当前编辑。");
        let previous = self.studio.key().zip(self.studio.saved.as_ref());
        let saved = self.library.save_design(previous, self.studio.design()?)?;
        self.launch.invalidate();
        self.studio.key = self.library.active().map(str::to_owned);
        self.studio.saved = Some(saved.clone());
        self.studio.draft = Some(saved);
        self.notice = if self.studio.issue().is_some() {
            "已保存草稿，补全交付要求后可新建任务"
        } else {
            "已保存到工作流库 · 尚未派单"
        }
        .into();
        Ok(())
    }

    fn launch_studio(&mut self) -> Result<()> {
        ensure!(
            self.studio.prose.inline.is_none(),
            "请先在规则手稿中应用或取消当前编辑。"
        );
        ensure!(!self.studio.overlay(), "请先完成当前编辑。");
        if let Some(issue) = self.studio.issue() {
            anyhow::bail!("{issue}");
        }
        ensure!(!self.studio.dirty(), "请先保存修改。");
        let key = self.studio.key().context("请先保存模板。")?;
        let draft = self.studio.design()?;
        ensure!(
            self.library.design(key)? == *draft,
            "原副本已更改，请重新打开。"
        );
        self.library.select(key)?;
        self.launch.invalidate();
        self.prepare_launch(false)
    }

    pub(crate) fn studio_command(&mut self, cmd: Command) -> Result<()> {
        use Command::*;
        use inspector::Command as Edit;
        use prose::Command as Write;
        use rules::Command as Rule;
        match cmd {
            TeamGoal { raw, source, code } => self.team_goal(raw, source, code)?,
            LibraryDraft {raw, append} => self.add_library_draft(raw, append)?,
            RoleTools(tools) => self.set_role_tools(tools)?,
            ReuseHook {role, hook} => {
                let orbita::workflow::library::HookAction::Workflow {event, mut rule} = hook.action else {
                    anyhow::bail!("输入框 Hook 只用于聊天草稿。")
                };
                let mut draft = self.editable_library_target()?;
                let local = !matches!(event.as_str(), "before_workflow" | "after_workflow");
                rule["name"] = json!(hook.name);
                draft.append_library_rule(local.then_some(role.as_str()), &event, rule)?;
                ensure!(&draft != self.studio.design()?, "这里已有相同的 Hook。");
                draft.check_library_hooks(self.studio.draft.as_ref())?;
                self.studio.commit(draft);
                self.notice = "已追加到同一事件末尾，可撤销。请检查规则顺序与交付要求。".into();
            }
            NewReply => self.studio_template(
                json!({
                    "name": "单角色回复",
                    "outcome": "reply",
                    "entry": "assistant",
                    "roles": {
                        "assistant": {
                            "name": "助手",
                            "tools": {},
                            "prompt": "Answer the user's request directly in the topic using the information provided. Ask for clarification when necessary."
                        }
                    }
                }),
                String::new(),
            )?,
            Home => self.switch_studio(State {
                view: self.studio.view,
                ..Default::default()
            })?,
            Resume => {
                ensure!(self.studio.can_resume(), "暂无待恢复的草稿。");
                self.restore_studio(self.studio.parked.len() - 1)?;
            }
            Restore(index) => self.restore_studio(index)?,
            View(view) => {
                ensure!(!self.studio.overlay(), "请先完成或关闭当前编辑。");
                self.studio.view = view;
                self.go(Page::Studio)?;
            }
            Preset(index) => self.set_input(
                GOAL,
                PRESETS.get(index).context("未找到这个示例。")?.to_string(),
            ),
            ClearGoal => self.set_input(GOAL, String::new()),
            Generate => self.generate_local_studio(None)?,
            GenerateKind(code) => self.generate_local_studio(Some(code))?,
            Manual => {
                let mut draft = Design::new(
                    json!({"name":"未命名工作流","entry":"writer","roles":{"writer":entry_template(false)},"hooks":{}}),
                );
                draft.faces.insert("writer".into(), 6);
                self.fresh_studio(draft)?;
            }
            Save => self.save_studio()?,
            Launch => self.launch_studio()?,
            Duplicate => self.duplicate_studio(self.studio.design()?.clone(), true)?,
            Copy(key) => self.duplicate_studio(self.library.design(&key)?, false)?,
            Open(key) => {
                self.library.select(&key)?;
                self.launch.invalidate();
                self.open_studio_selection()?;
            }
            OpenRecording { task, key } => {
                let run = self.run.as_ref().context("请先打开运行记录。")?;
                ensure!(
                    self.page == Page::Run && run.id == task,
                    "运行记录已切换，请重新选择。"
                );
                if run.context.read_only
                    || !self.studio.can_reopen_recording(&key, &run.definition)
                    || !self.library.select_recording(&key, &run.context.digest)?
                {
                    self.tracking_command(super::tracking::Command::View(
                        super::tracking::Document::Snapshot,
                    ))?;
                    self.notice = "工作流副本已更改，已打开本次运行的只读快照。".into();
                } else {
                    self.launch.invalidate();
                    self.open_studio_selection()?;
                }
            }
            Undo | Redo => self.studio.history(matches!(cmd, Undo))?,
            Rename => {
                self.set_input(RENAME, self.studio.design()?.name().into());
                self.studio.dialog = Dialog::Rename;
            }
            Brief => {
                self.set_input(BRIEF, self.studio.design()?.brief.clone());
                self.studio.dialog = Dialog::Brief;
            }
            ResetBrief => {
                ensure!(self.studio.dialog == Dialog::Brief, "请先打开本次简报。");
                let original = self.studio.design()?.original.clone();
                ensure!(!original.is_empty(), "这份模板没有附带最初的要求。");
                self.set_input(BRIEF, original);
            }
            Trials => self.studio.dialog = Dialog::Trials,
            Dismiss => self.studio.dialog = Dialog::None,
            Apply => {
                let mut next = self.studio.design()?.clone();
                match self.studio.dialog {
                    Dialog::Rename => {
                        let title = self.value(RENAME).trim();
                        ensure!(
                            !title.is_empty() && !title.contains('\0'),
                            "请填写有效名称。"
                        );
                        next.raw["name"] = json!(title);
                    }
                    Dialog::Brief => {
                        next.brief = self.value(BRIEF).into();
                    }
                    _ => anyhow::bail!("请先选择要编辑的内容。"),
                }
                self.studio.commit(next);
                self.studio.dialog = Dialog::None;
            }
            Inspector(c) => self.inspector_command(c)?,
            Rules(c) => self.rules_command(c)?,
            Prose(c) => self.prose_command(c)?,
            Role(id) => {
                // A role picker has no text draft. Choosing “edit current role”
                // finishes the pick, while actual text edits stay parked.
                if matches!(self.studio.prose.inline, Some(prose::Inline::Call(_, prose::CallField::Source | prose::CallField::Target))) {
                    self.prose_command(Write::CancelEdit)?;
                }
                self.inspector_command(Edit::Role(id))?;
            }
            Search(id) => self.inspector_command(Edit::Search(id))?,
            Add => self.inspector_command(Edit::Add)?,
            Connect(id) => self.inspector_command(Edit::Connect(id))?,
            Call(from, to) => self.inspector_command(Edit::Call(from, to))?,
            Delivery => self.inspector_command(Edit::Delivery)?,
            Hooks(role) => self.rules_command(Rule::Hooks(role))?,
            Hook(hook) => self.rules_command(Rule::Hook(hook))?,
            Preview => {
                self.studio.dialog = Dialog::None;
                self.rules_command(Rule::Preview)?;
            }
            Revise => self.prose_command(Write::Revise)?,
            ReviseRole(id) => self.prose_command(Write::ReviseRole(id))?,
            ReviseCall(from, to) => self.prose_command(Write::ReviseCall(from, to))?,
        }
        Ok(())
    }
}
