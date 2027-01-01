//! One proposal belongs to a specific text, scope and unsaved Studio definition.
use super::{Design, Key, Model, Page, inspector};
use anyhow::{Context, Result, ensure};
use orbita::workflow::template;
use serde_json::Value;

mod changes;
pub(crate) use changes::Change;
use changes::{local, projected};

pub const INPUT: Key = Key::Studio(70);
mod inline;
pub use inline::{CallField, CallLine, Constraints, FileKind, Inline};

#[derive(Clone, Debug)]
pub struct RuleMove {
    pub role: String,
    pub event: orbita_app::engine::workflows::Event,
    pub index: usize,
    pub declarations: std::sync::Arc<Value>,
}

#[derive(Clone, Debug)]
pub enum Command {
    Edit(Inline),
    Apply,
    Assign(String),
    CancelEdit,
    MoveCall(CallLine, usize),
    MoveConstraint(std::sync::Arc<Constraints>, usize, usize),
    MoveRule(Box<RuleMove>, usize),
    Revise,
    ReviseRole(String),
    ReviseCall(String, String),
    Cancel,
    Pick,
    Scope(Target),
    Idea(&'static str),
    Preview,
    Ask,
    Accept(usize),
    Ignore(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    Workflow,
    Role(String),
    Call(String, String),
    // An undo can bring back the same ID. Only the user can reassign the text.
    Missing,
}

impl Target {
    pub(crate) fn available(&self, design: &Design) -> bool {
        match self {
            Self::Workflow => true,
            Self::Role(id) => design.role(id).is_object(),
            Self::Call(from, to) => {
                design.references(from).contains(to)
                    && inspector::call_when(design, from, to).is_some()
            }
            Self::Missing => false,
        }
    }
}

#[derive(Default)]
pub struct State {
    pub inline: Option<Inline>,
    pub target: Target,
    pub picking: bool,
    pub proposal: Option<Proposal>,
    sheet: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stamp {
    base: Design,
    target: Target,
    text: String,
}

pub struct Proposal {
    stamp: Stamp,
    pub entries: Vec<Change>,
    pub warning: String,
    pub online: bool,
    pub source: Option<(String, usize)>,
}

impl State {
    pub(super) fn design_changed(&mut self, design: &Design) {
        self.proposal = None;
        if !self.target.available(design) {
            self.target = Target::Missing;
        }
    }

    pub fn open(&self) -> bool {
        self.sheet
    }

    pub fn current(&self, design: &Design, text: &str) -> Option<&Proposal> {
        self.proposal
            .as_ref()
            .filter(|p| p.stamp.matches(design, &self.target, text))
    }
}

impl Stamp {
    fn matches(&self, design: &Design, target: &Target, text: &str) -> bool {
        self.text == text && &self.target == target && &self.base == design
    }

    pub(crate) fn prompt(&self) -> Result<String> {
        let scope = match &self.target {
            Target::Missing => anyhow::bail!("原修改范围已失效，请重新选择。"),
            Target::Workflow => "Keep the entry role ID unchanged.".to_owned(),
            Target::Role(id) => format!(
                "Change only fields on role {id}. Keep all other roles and workflow fields unchanged."
            ),
            Target::Call(from, to) => format!(
                "Change only the condition of the existing delegation from {from} to @{to} in its prompt. Preserve the directive format and all other text exactly."
            ),
        };
        let request = format!(
            "{scope} Write model-facing prompts in English. User request follows verbatim.\n{}",
            self.text
        );
        template::prompt(&request, Some(&self.base.raw))
    }
}

impl Model {
    pub(crate) fn prose_command(&mut self, cmd: Command) -> Result<()> {
        let design = self.studio.design()?;
        if self.studio.prose.inline.is_some() {
            ensure!(
                matches!(
                    cmd,
                    Command::Apply
                        | Command::Assign(_)
                        | Command::CancelEdit
                        | Command::MoveRule(..)
                ),
                "请先在规则手稿中应用或取消当前编辑。"
            );
        }
        match cmd {
            Command::Edit(inline) => {
                ensure!(
                    self.value(INPUT).is_empty() && !self.studio.prose.open(),
                    "已保留修改要求，请先处理「用一句话修改」中的内容。"
                );
                self.inputs.insert(INPUT, inline.original().to_owned());
                self.studio.prose.inline = Some(inline);
            }
            Command::Apply | Command::Assign(_) => {
                let inline = self
                    .studio
                    .prose
                    .inline
                    .as_ref()
                    .context("请先选择编辑内容。")?;
                let mut next = design.clone();
                match cmd {
                    Command::Assign(id) => inline.assign(&mut next, &id)?,
                    _ => inline.update(&mut next, self.value(INPUT))?,
                }
                next.validate()?;
                self.studio.commit(next);
                self.studio.prose.inline = None;
                self.inputs.remove(&INPUT);
            }
            Command::CancelEdit => {
                ensure!(self.studio.prose.inline.is_some(), "请先选择编辑内容。");
                self.studio.prose.inline = None;
                self.inputs.remove(&INPUT);
            }
            Command::MoveConstraint(list, from, to) => {
                let mut next = design.clone();
                list.move_to(&mut next, from, to)?;
                next.validate()?;
                self.studio.commit(next);
            }
            Command::MoveCall(source, at) => {
                let mut next = design.clone();
                source.move_to(&mut next, at)?;
                next.validate()?;
                self.studio.commit(next);
            }
            Command::MoveRule(source, at) => {
                let mut next = design.clone();
                let owner = if source.event.global() {
                    &mut next.raw
                } else {
                    &mut next.raw["roles"][&source.role]
                };
                let list = &mut owner["hooks"][source.event.name()];
                ensure!(
                    list == source.declarations.as_ref(),
                    "规则已更改，请重新拖动。"
                );
                let list = list.as_array_mut().context("未找到这组规则。")?;
                ensure!(
                    source.index < list.len() && at < list.len(),
                    "规则位置已失效。"
                );
                let item = list.remove(source.index);
                list.insert(at, item);
                next.validate()?;
                self.studio.commit(next);
            }
            Command::Revise if self.studio.prose.target == Target::Missing => {
                self.studio.prose.sheet = true;
                self.studio.prose.picking = true;
            }
            Command::Revise
            | Command::ReviseRole(_)
            | Command::ReviseCall(_, _)
            | Command::Scope(_) => {
                let unsent = !self.value(INPUT).is_empty();
                let resume = unsent && !self.studio.prose.open();
                let shortcut = matches!(cmd, Command::ReviseRole(_) | Command::ReviseCall(..));
                let target = match cmd {
                    Command::ReviseRole(id) => Target::Role(id),
                    Command::ReviseCall(from, to) => Target::Call(from, to),
                    Command::Scope(target) => target,
                    // The inline composer and revision sheet share one request.
                    Command::Revise if resume => self.studio.prose.target.clone(),
                    _ => Target::Workflow,
                };
                ensure!(target.available(design), "原修改范围已失效，请重新选择。");
                let prose = &mut self.studio.prose;
                // The Inspector can start a call edit from a general workflow request.
                // A shortcut must never reassign an already scoped draft.
                let from_workflow =
                    self.studio.inspector.open() && prose.target == Target::Workflow;
                prose.picking = unsent && shortcut && target != prose.target && !from_workflow;
                if !prose.picking {
                    prose.target = target;
                }
                prose.sheet = true;
                prose.proposal = None;
            }
            Command::Pick => {
                self.studio.prose.sheet = true;
                self.studio.prose.picking = !self.studio.prose.picking;
            }
            Command::Cancel => {
                let prose = &mut self.studio.prose;
                prose.sheet = false;
                prose.picking = false;
                prose.proposal = None;
            }
            Command::Idea(text) => {
                ensure!(
                    self.value(INPUT).trim().is_empty() || self.value(INPUT) == text,
                    "已保留当前要求。请先清空输入再使用示例。"
                );
                self.inputs.insert(INPUT, text.into());
                self.studio.prose.proposal = None;
            }
            Command::Preview | Command::Ask => {
                ensure!(
                    self.studio.prose.target.available(design),
                    "原修改范围已失效，请重新选择。"
                );
                let text = self.value(INPUT).to_owned();
                ensure!(!text.trim().is_empty(), "请先输入修改内容。");
                let stamp = Stamp {
                    base: design.clone(),
                    target: self.studio.prose.target.clone(),
                    text,
                };
                if matches!(cmd, Command::Ask) {
                    ensure!(
                        !changes::negative(&stamp.text),
                        "删除或停用请直接编辑对应角色或规则。没有发送请求。"
                    );
                    return self.chat_revision(stamp);
                }
                let (entries, warning) = local(&stamp)?;
                self.present(Proposal {
                    stamp,
                    entries,
                    warning,
                    online: false,
                    source: None,
                });
            }
            Command::Accept(index) | Command::Ignore(index) => {
                let proposal = self
                    .studio
                    .prose
                    .current(design, self.value(INPUT))
                    .context("输入、范围或草稿已变更，请重新预览。")?;
                let item = proposal
                    .entries
                    .get(index)
                    .context("建议已失效，请重新预览。")?;
                let next = if matches!(cmd, Command::Accept(_)) {
                    Some(item.apply(design)?)
                } else {
                    None
                };
                // Only the remaining fields of this accepted preview can be
                // rebased. All other edits invalidate the entire preview.
                let mut proposal = self.studio.prose.proposal.take().unwrap();
                proposal.entries.remove(index);
                if let Some(next) = next {
                    self.studio.commit(next);
                    proposal.stamp.base = self.studio.design()?.clone();
                    self.notice = "已采纳一项修改 · 可撤销".into();
                }
                if proposal.entries.is_empty() {
                    self.studio.prose.sheet = false;
                    if matches!(cmd, Command::Accept(_)) {
                        self.inputs.remove(&INPUT);
                    }
                } else if self.studio.prose.target == proposal.stamp.target {
                    self.studio.prose.proposal = Some(proposal);
                }
            }
        }
        Ok(())
    }

    fn present(&mut self, proposal: Proposal) {
        self.studio.prose.sheet = true;
        self.studio.prose.picking = false;
        self.studio.prose.proposal = Some(proposal);
    }

    pub(crate) fn receive_revision(&mut self, stamp: Stamp, raw: Value) -> Result<()> {
        ensure!(
            stamp.matches(
                self.studio.design()?,
                &self.studio.prose.target,
                self.value(INPUT)
            ),
            "原稿、范围或输入已更改，未采用模型建议。"
        );
        let (entries, warning) = projected(&stamp, &raw)?;
        self.page = Page::Studio;
        self.present(Proposal {
            stamp,
            entries,
            warning,
            online: true,
            source: self
                .talk
                .as_ref()
                .map(|chat| (chat.id.clone(), chat.messages.len())),
        });
        Ok(())
    }
}
