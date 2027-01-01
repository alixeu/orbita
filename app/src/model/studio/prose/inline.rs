//! The manuscript edits the same role fields and prompt suffix as the inspector.
use super::{Design, Value, inspector};
use anyhow::{Context, Result, bail, ensure};
use inspector::Directive;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Reference,
    Deliverable,
}

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Reference => "文件引用",
            Self::Deliverable => "交付物",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Reference => "Read this project file as input: ",
            Self::Deliverable => "Write the deliverable to this project file: ",
        }
    }

    // Studio appends paths immediately before the generated calls. An example
    // elsewhere in the prompt (including a Markdown code block) is user text.
    fn line(self, body: &str) -> Option<std::ops::Range<usize>> {
        let mut tail = body;
        while let Some((before, line)) = tail.rsplit_once('\n') {
            if line.starts_with(self.prefix()) {
                return Some(before.len() + 1..tail.len());
            }
            if ![Self::Reference, Self::Deliverable]
                .iter()
                .any(|kind| line.starts_with(kind.prefix()))
            {
                break;
            }
            tail = before;
        }
        None
    }

    pub fn without_paths(body: &str) -> &str {
        [Self::Reference, Self::Deliverable]
            .into_iter()
            .filter_map(|kind| kind.line(body))
            .map(|line| line.start - 1)
            .min()
            .map_or(body, |end| &body[..end])
    }

    pub fn value(self, design: &Design) -> &str {
        let prompt = design.role(design.entry())["prompt"]
            .as_str()
            .unwrap_or_default();
        let (body, _) = inspector::split_prompt(prompt);
        self.line(body)
            .map(|range| &body[range][self.prefix().len()..])
            .unwrap_or_default()
    }

    fn update(self, design: &mut Design, value: &str) -> Result<()> {
        ensure!(!value.contains(['\n', '\r']), "请输入单行文件路径。");
        let id = design.entry().to_owned();
        let prompt = design.role(&id)["prompt"]
            .as_str()
            .context("请先设置入口角色指令。")?;
        // Keep the generated delegation directives at the end of the prompt.
        let (body, calls) = inspector::split_prompt(prompt);
        let mut next = prompt.to_owned();
        let line = format!("{}{value}", self.prefix());
        if let Some(range) = self.line(body) {
            if value.is_empty() {
                next.replace_range(range.start - 1..range.end, "");
            } else {
                next.replace_range(range, &line);
            }
        } else if !value.is_empty() {
            next.insert_str(body.len(), &format!("\n{line}"));
        }
        ensure!(
            inspector::split_prompt(&next).1 == calls,
            "文件路径变更会影响委派说明，请检查原文中的引用。"
        );
        design.raw["roles"][&id]["prompt"] = Value::String(next);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallField {
    Source,
    Target,
    When,
    Result,
    Material,
}

impl CallField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "发起角色",
            Self::Target => "接收角色",
            Self::When => "调用条件",
            Self::Result => "执行内容与预期结果",
            Self::Material => "共享材料",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CallLine {
    pub from: String,
    pub index: usize,
    pub calls: Arc<Vec<Directive>>,
}

impl CallLine {
    pub fn call(&self) -> &Directive {
        &self.calls[self.index]
    }

    fn replace(&self, d: &mut Design, next: &[Directive]) -> Result<()> {
        ensure!(
            d.directives(&self.from) == *self.calls,
            "委派说明已变化，请重新选择。"
        );
        d.set_directives(&self.from, next)
    }

    pub(super) fn move_to(&self, d: &mut Design, index: usize) -> Result<()> {
        let mut next = self.calls.as_ref().clone();
        ensure!(index < next.len(), "目标位置已变化，请重新拖动。");
        let call = next.remove(self.index);
        next.insert(index, call);
        self.replace(d, &next)
    }
}

// Like file references, these are instructions in the entry prompt. They
// never grant capabilities or change the workflow's review requirements.
#[derive(Clone, Debug, PartialEq)]
pub struct Constraints {
    entry: String,
    pub lines: Vec<String>,
}

impl Constraints {
    const PREFIX: &'static str = "Execution constraint: ";

    fn split(mut body: &str) -> (&str, Vec<String>) {
        let mut lines = Vec::new();
        while let Some((before, line)) = body.rsplit_once('\n') {
            let Some(value) = line.strip_prefix(Self::PREFIX) else {
                break;
            };
            lines.push(value.to_owned());
            body = before;
        }
        lines.reverse();
        (body, lines)
    }

    pub fn summary(body: &str) -> &str {
        Self::split(FileKind::without_paths(body)).0
    }

    pub fn read(d: &Design) -> Self {
        let prompt = d.role(d.entry())["prompt"].as_str().unwrap_or_default();
        let body = inspector::split_prompt(prompt).0;
        Self {
            entry: d.entry().into(),
            lines: Self::split(FileKind::without_paths(body)).1,
        }
    }

    fn replace(&self, d: &mut Design, lines: Vec<String>) -> Result<()> {
        ensure!(Self::read(d) == *self, "入口或约束已变化，请重新编辑。");
        let prompt = d.role(&self.entry)["prompt"]
            .as_str()
            .context("请先设置入口角色指令。")?;
        let (body, calls) = inspector::split_prompt(prompt);
        let end = FileKind::without_paths(body).len();
        let start = Self::summary(body).len();
        let mut next = prompt[..start].to_owned();
        for line in &lines {
            next.push('\n');
            next.push_str(Self::PREFIX);
            next.push_str(line);
        }
        next.push_str(&prompt[end..]);
        let (updated, parsed) = inspector::split_prompt(&next);
        ensure!(
            parsed == calls && Self::split(FileKind::without_paths(updated)).1 == lines,
            "请检查约束中的代码块和角色引用，保留原有委派说明。"
        );
        d.raw["roles"][&self.entry]["prompt"] = Value::String(next);
        Ok(())
    }

    pub(super) fn move_to(&self, d: &mut Design, from: usize, to: usize) -> Result<()> {
        let mut lines = self.lines.clone();
        ensure!(
            from < lines.len() && to < lines.len(),
            "约束位置已变化，请重新排序。"
        );
        let line = lines.remove(from);
        lines.insert(to, line);
        self.replace(d, lines)
    }
}

#[derive(Clone, Debug)]
pub enum Inline {
    Constraint(Arc<Constraints>, usize),
    Call(CallLine, CallField),
    File(FileKind, String, String),
    Duty(String, String),
}

impl Inline {
    pub(super) fn original(&self) -> &str {
        match self {
            Self::Call(line, field) => match field {
                CallField::When => &line.call().when,
                CallField::Result => &line.call().result,
                CallField::Material => &line.call().material,
                CallField::Source | CallField::Target => "",
            },
            Self::Constraint(list, index) => list.lines.get(*index).map_or("", String::as_str),
            Self::File(_, _, original) | Self::Duty(_, original) => original,
        }
    }

    pub(super) fn update(&self, d: &mut Design, value: &str) -> Result<()> {
        match self {
            Self::Call(line, field) => {
                let mut calls = line.calls.as_ref().clone();
                let call = &mut calls[line.index];
                let slot = match field {
                    CallField::When => &mut call.when,
                    CallField::Result => &mut call.result,
                    CallField::Material => &mut call.material,
                    _ => bail!("请选择角色。"),
                };
                ensure!(!value.trim().is_empty(), "请填写{}。", field.label());
                *slot = value.into();
                line.replace(d, &calls)
            }
            Self::Constraint(list, index) => {
                ensure!(!value.contains(['\n', '\r']), "每条约束请填写一行。");
                let mut lines = list.lines.clone();
                if *index == lines.len() {
                    ensure!(!value.trim().is_empty(), "请填写约束。");
                    lines.push(value.into());
                } else if value.trim().is_empty() {
                    lines.remove(*index);
                } else {
                    lines[*index] = value.into();
                }
                list.replace(d, lines)
            }
            Self::File(kind, entry, original) => {
                ensure!(
                    d.entry() == entry && kind.value(d) == original,
                    "入口角色或文件已变化，请取消后重新编辑。"
                );
                if original != value {
                    kind.update(d, value.trim())?;
                }
                Ok(())
            }
            Self::Duty(id, original) => {
                ensure!(
                    d.role(id)["description"].as_str().unwrap_or_default() == original,
                    "角色职责已变化，请取消后重新编辑。"
                );
                let role = d.raw["roles"]
                    .get_mut(id)
                    .and_then(Value::as_object_mut)
                    .context("角色已移除。")?;
                if value.trim().is_empty() {
                    role.remove("description");
                } else {
                    role.insert("description".into(), Value::String(value.into()));
                }
                Ok(())
            }
        }
    }

    pub(super) fn assign(&self, d: &mut Design, id: &str) -> Result<()> {
        let Self::Call(line, field @ (CallField::Source | CallField::Target)) = self else {
            bail!("请先选择要更换的角色。")
        };
        ensure!(d.role(id).is_object(), "角色已移除。");
        let mut calls = line.calls.as_ref().clone();
        let mut call = calls.remove(line.index);
        if *field == CallField::Source {
            ensure!(!d.is_web(id), "公开检索角色不能发起委派。");
            let mut target = d.directives(id);
            ensure!(
                !target.iter().any(|c| c.id == call.id),
                "该方向已有委派说明。"
            );
            target.push(call);
            line.replace(d, &calls)?;
            d.set_directives(id, &target)
        } else {
            ensure!(!calls.iter().any(|c| c.id == id), "该方向已有委派说明。");
            if d.is_web(id) {
                call.material = inspector::PUBLIC.into();
            }
            call.id = id.into();
            calls.insert(line.index, call);
            line.replace(d, &calls)
        }
    }
}
