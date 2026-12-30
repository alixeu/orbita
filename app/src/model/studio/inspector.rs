//! Inspector transactions stay local until the outer editor is accepted.
use super::{Design, entry_template, reference_spans, review_template, rules};
use crate::{
    avatars,
    model::{Key, Model},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

mod delivery;
mod relations;
pub use delivery::can_review;
mod roles;
pub(crate) use relations::split as split_prompt;
pub use relations::{Directive, PUBLIC, call_when, directive, set_call_when};
pub use roles::hook_target;

pub const NAME: Key = Key::Studio(10);
pub const DESC: Key = Key::Studio(11);
pub const PROMPT: Key = Key::Studio(12);
pub const ID: Key = Key::Studio(13);
pub const MODEL: Key = Key::Studio(14);
pub const QUERY: Key = Key::Studio(15);
pub const WHEN: Key = Key::Studio(16);
pub const RESULT: Key = Key::Studio(17);
pub const MATERIAL: Key = Key::Studio(18);
pub const RAW: Key = Key::Studio(19);

#[derive(Clone, Debug)]
pub enum Command {
    Role(String),
    Search(String),
    Delegates(String),
    Add,
    Connect(String),
    Call(String, String),
    Delivery,
    Close,
    Back,
    Save,
    Tab(usize),
    Advanced,
    Model(String),
    Thinking(Option<String>),
    Full,
    Original,
    Faces,
    Face(usize),
    Random,
    Mention,
    MentionAt(usize, usize),
    Insert(String),
    RemoveToken(usize, String),
    RemoveDirective(usize),
    SelfCall(u8),
    WaitFor(String),
    Prefer(String),
    Incoming(String),
    Web,
    ConfirmWeb,
    Citations,
    Entry,
    Delete,
    ConfirmDelete,
    Custom,
    Bundle(&'static str),
    Wait,
    Remove,
    Disconnect,
    Preview,
    Required,
    Revise,
    Code(bool),
    Reviewer(Option<String>),
    Reviewers,
    Profiles,
    Replace(String, String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    #[default]
    None,
    Role,
    Faces,
    Mention,
    ConfirmWeb,
    Delete,
    Connect,
    Call,
    Delivery,
    Reviewers,
}

#[derive(Default)]
pub struct State {
    pub screen: Screen,
    pub source: String,
    pub id: String,
    pub role: Value,
    pub face: usize,
    pub new: bool,
    pub custom: bool,
    pub tab: usize,
    pub entry: bool,
    pub advanced: bool,
    pub full: bool,
    pub token: Option<(usize, usize)>,
    pub calls: Vec<Directive>,
    pub incoming_changes: std::collections::HashSet<String>,
    pub web_bundle: bool,
    pub wait: bool,
    pub remove: bool,
    pub disconnect: bool,
    pub handwritten: bool,
    pub existing: bool,
    pub preview: Option<String>,
    pub refreshed: bool,
    pub code: bool,
    pub reviewer: Option<String>,
    pub replacements: Vec<(String, String)>,
    pub profiles: bool,
    pub error: String,
    localized: Vec<(Key, String, String)>,
}
impl State {
    /// Only native input changes invalidate a localized gloss. A paste of
    /// the same visible string is still a literal user-authored instruction.
    pub fn user_edited(&mut self, key: Key) {
        self.localized.retain(|(field, _, _)| *field != key);
    }
    pub fn localized(&self) -> bool {
        !self.localized.is_empty()
    }
    pub fn open(&self) -> bool {
        self.screen != Screen::None
    }
}

pub fn matches(query: &str, value: &str) -> bool {
    value
        .to_lowercase()
        .contains(&query.trim().trim_start_matches('@').to_lowercase())
}

fn fresh(d: &Design, prefix: &str) -> String {
    std::iter::once(prefix.to_string())
        .chain((2..).map(|i| format!("{prefix}{i}")))
        .find(|id| d.raw["roles"].get(id).is_none())
        .unwrap()
}
fn setting(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().into()
}
fn hooks<'a>(v: &'a Value, event: &str) -> &'a [Value] {
    v["hooks"][event]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}
pub use orbita::workflow::roles::uses_native_search as web;
pub fn cited(v: &Value) -> bool {
    hooks(v, "after_agent")
        .iter()
        .any(|h| h["handler"] == "collect_citations" && h["async"] != true)
}
fn set_cited(v: &mut Value, on: bool) {
    if on == cited(v) {
        return;
    }
    let mut list = hooks(v, "after_agent").to_vec();
    if on {
        list.push(json!({"handler":"collect_citations"}))
    } else {
        list.retain(|h| h["handler"] != "collect_citations")
    }
    v["hooks"]["after_agent"] = json!(list);
}

impl Model {
    // A Chinese gloss belongs only to its source field in this editor. Never
    // reverse-translate user text or serialize a display label on a no-op save.
    fn localize(&mut self, key: Key, label: String) {
        let source = self.value(key).to_owned();
        if source != label && !source.is_empty() {
            self.studio
                .inspector
                .localized
                .push((key, label.clone(), source));
            self.set_input(key, label);
        }
    }
    fn authored(&self, key: Key) -> &str {
        let value = self.value(key);
        self.studio
            .inspector
            .localized
            .iter()
            .find(|(k, label, _)| *k == key && value == label)
            .map_or(value, |(_, _, source)| source)
    }
    pub(crate) fn inspector_command(&mut self, cmd: Command) -> Result<()> {
        self.studio.inspector.error.clear();
        self.studio.inspector.refreshed = false;
        let result = self.inspector_action(cmd);
        if let Err(e) = &result {
            self.studio.inspector.error = e.to_string();
        }
        result
    }
    fn finish_inspector(&mut self, next: Design) -> Result<()> {
        next.validate()?;
        if self.studio.design()? != &next {
            self.studio.commit(next);
        }
        self.studio.inspector = State::default();
        Ok(())
    }
    fn inspector_action(&mut self, cmd: Command) -> Result<()> {
        use Command::*;
        let s = &mut self.studio.inspector;
        match cmd {
            Close => *s = State::default(),
            Back => match s.screen {
                Screen::Faces | Screen::Mention | Screen::ConfirmWeb | Screen::Delete => {
                    s.screen = Screen::Role;
                    self.set_input(QUERY, String::new());
                }
                Screen::Reviewers => s.screen = Screen::Delivery,
                Screen::Call if s.custom => s.screen = Screen::Role,
                Screen::Call => {
                    let from = s.source.clone();
                    return self.open_connect(from);
                }
                _ => *s = State::default(),
            },
            Save => {
                return match s.screen {
                    Screen::Role => self.accept_role(),
                    Screen::Call => self.accept_call(),
                    Screen::Delivery => self.accept_delivery(),
                    _ => bail!("请先完成当前选择。"),
                };
            }
            Original => {
                for (key, label, source) in std::mem::take(&mut s.localized) {
                    if self.value(key) == label {
                        self.set_input(key, source);
                    }
                }
            }
            Role(id) => self.open_role(Some(id), 0, String::new())?,
            Delegates(id) => self.open_role(Some(id), 2, String::new())?,
            Search(id) => self.open_role(Some(id), 1, String::new())?,
            Add => self.open_role(None, 0, String::new())?,
            Custom => {
                let source = s.source.clone();
                self.open_role(None, 0, source)?;
            }
            Connect(id) => self.open_connect(id)?,
            Call(from, to) => {
                if s.screen == Screen::Role {
                    ensure!(
                        &self.role_projection()?.0 == self.studio.design()?,
                        "请先完成当前角色的修改，再打开委派说明。"
                    );
                }
                self.open_call(from, to, None, false)?;
            }
            Bundle(kind) => self.bundle(kind)?,
            Delivery => {
                let d = self.studio.design()?;
                self.open_delivery(d.entry().to_owned(), d.code(), None)?;
            }
            Required | Revise => {
                let (from, to) = (s.source.clone(), s.id.clone());
                let is_existing = s.existing;
                if is_existing {
                    ensure!(
                        self.proposed_prompt()? == self.studio.design()?.role(&from)["prompt"],
                        "请先预览并采纳当前委派修改，或取消后重开。"
                    );
                }
                if matches!(cmd, Required) {
                    ensure!(
                        can_review(self.studio.design()?, &from, &to),
                        "请选择独立复核人。"
                    );
                    self.open_delivery(from, self.studio.design()?.code(), Some(to))?;
                } else {
                    self.prose_command(super::prose::Command::ReviseCall(from, to))?;
                    self.studio.inspector = State::default();
                }
            }
            Code(code) => {
                s.code = code;
                s.replacements.clear();
            }
            Reviewer(id) => {
                s.reviewer = id;
                s.screen = Screen::Delivery;
                s.replacements.clear();
            }
            Reviewers => {
                s.screen = Screen::Reviewers;
                self.set_input(QUERY, String::new());
            }
            Profiles => s.profiles = !s.profiles,
            Replace(id, key) => {
                let p = (id, key);
                if s.replacements.contains(&p) {
                    s.replacements.retain(|v| v != &p)
                } else {
                    s.replacements.push(p)
                }
            }
            SelfCall(limit) if s.screen == Screen::Call => {
                ensure!(
                    s.source == s.id && !s.remove && !web(&s.role),
                    "请选择自身关系。"
                );
                ensure!(limit <= 3, "连续自调用上限为 3 次。");
                s.role["self_call_limit"] = json!(limit);
            }
            Wait => s.wait = !s.wait,
            Remove | Disconnect => {
                ensure!(s.screen == Screen::Call && !s.new, "请先选择已有关系。");
                let disconnect = matches!(cmd, Disconnect);
                s.remove = !s.remove || s.disconnect != disconnect;
                s.disconnect = s.remove && disconnect;
                self.studio.inspector.preview = self.proposed_prompt().ok();
            }
            Preview => {
                self.studio.inspector.preview = Some(self.proposed_prompt()?);
            }
            _ => self.edit_role(cmd)?,
        }
        Ok(())
    }
}
