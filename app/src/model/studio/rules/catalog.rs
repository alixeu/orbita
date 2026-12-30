//! A name explicitly links declarations. Anonymous declarations never share identity.
use super::{Command, Design, Edit, Hook, declaration::list, scope};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub fn raw<'a>(d: &'a Design, h: &Hook) -> &'a Value {
    let owner = if h.event.global() {
        &d.raw
    } else {
        d.role(&h.role)
    };
    &owner["hooks"][h.event.name()][h.index]
}

pub fn target<'a>(d: &'a Design, h: &Hook) -> Option<&'a str> {
    raw(d, h)["target"].as_str()
}

pub fn action(d: &Design, handler: &str) -> String {
    match handler {
        super::LOCAL => "Bash · 本地通知",
        super::SEND => "发送会话消息",
        "sample" => "采样检查",
        "github_sync" => "同步到 GitHub",
        "run_checks" => "候选检查",
        "collect_citations" => "核验引用",
        "offer_handoff" => "提供后续选择",
        other => {
            return other
                .strip_prefix("agent:")
                .map(|id| format!("调用 {}", d.label(id)))
                .unwrap_or_else(|| "未识别的动作".into());
        }
    }
    .into()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub hooks: Vec<Hook>,
}

pub fn groups(d: &Design) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut names = std::collections::HashMap::<String, usize>::new();
    for hook in d.hooks() {
        let name = if let Some(name) = raw(d, &hook)["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(&i) = names.get(name) {
                groups[i].hooks.push(hook);
                continue;
            }
            names.insert(name.into(), groups.len());
            name.into()
        } else {
            action(d, &hook.handler)
        };
        groups.push(Group {
            name,
            hooks: vec![hook],
        });
    }
    groups
}

// Only hook activations can form a recursive chain here. Ordinary delegations
// (including self-delegation) and workflow-level events are independent.
pub(crate) fn check_activation(d: &Design, h: &Hook) -> Result<()> {
    let Some(target) = h
        .handler
        .strip_prefix("agent:")
        .filter(|_| !h.event.global())
    else {
        return Ok(());
    };
    let hooks = d.hooks();
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![target];
    while let Some(id) = stack.pop() {
        ensure!(id != h.role, "规则会循环激活角色，请更换来源或执行角色。");
        if visited.insert(id) {
            stack.extend(
                hooks
                    .iter()
                    .filter(|step| !step.event.global() && step.role == id)
                    .filter_map(|step| step.handler.strip_prefix("agent:")),
            );
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct Form {
    pub(super) base: Box<Design>,
    originals: Vec<Hook>,
    pub sources: Vec<Edit>,
    pub selected: usize,
}

impl Form {
    pub(super) fn new(d: &Design, index: Option<usize>) -> Result<(Self, String)> {
        let group = index
            .map(|i| {
                groups(d)
                    .into_iter()
                    .nth(i)
                    .context("规则已更改，请重新打开。")
            })
            .transpose()?;
        let Group { name, hooks } = group.unwrap_or(Group {
            name: String::new(),
            hooks: vec![],
        });
        let mut sources = vec![];
        for h in &hooks {
            sources.push(Edit::new(d, scope(h).into(), Some(h.clone()))?);
        }
        if sources.is_empty() {
            sources.push(Edit::new(d, d.entry().into(), None)?);
        }
        Ok((
            Self {
                base: Box::new(d.clone()),
                originals: hooks,
                sources,
                selected: 0,
            },
            name,
        ))
    }
    pub(super) fn duplicate(d: &Design, index: usize) -> Result<(Self, String)> {
        let (mut form, name) = Self::new(d, Some(index))?;
        form.originals.clear();
        for source in &mut form.sources {
            source.original = None;
        }
        let catalog = groups(d);
        let mut candidate = format!("{name} 副本");
        let mut n = 2;
        while catalog.iter().any(|g| g.name.trim() == candidate) {
            candidate = format!("{name} 副本 {n}");
            n += 1;
        }
        Ok((form, candidate))
    }

    pub fn existing(&self) -> bool {
        !self.originals.is_empty()
    }
    pub fn current(&self) -> &Edit {
        &self.sources[self.selected]
    }
    pub fn compatible(&self) -> bool {
        let h = &self.sources[0].hook;
        self.sources.iter().all(|s| {
            s.hook.handler == h.handler
                && (h.handler != super::SEND
                    || (s.recipient == self.sources[0].recipient
                        && s.message == self.sources[0].message
                        && s.forward == self.sources[0].forward
                        && s.attachments == self.sources[0].attachments))
                && (!(h.asynchronous && h.handler.starts_with("agent:"))
                    || (s.model == self.sources[0].model && s.thinking == self.sources[0].thinking))
                && s.hook.asynchronous == h.asynchronous
                && (!(h.handler == "sample" || (h.asynchronous && h.handler.starts_with("agent:")))
                    || s.hook.prompt == h.prompt)
        })
    }
    pub(super) fn change(&mut self, d: &Design, cmd: Command, prompt: &str) -> Result<()> {
        use Command::*;
        let len = self.sources.len();
        // Keep each conflicting source's in-progress text until explicitly unified.
        if !self.compatible() {
            self.sources[self.selected].hook.prompt = prompt.into();
        } else if let Event(event) = &cmd
            && *event != super::Event::AfterTool
        {
            // A shared action may only forward results available to every source.
            for source in &mut self.sources {
                source.forward = false;
            }
        }
        let source = &mut self.sources[self.selected];
        match cmd {
            SelectSource(i) if i < len => self.selected = i,
            AddSource => {
                let mut next = source.clone();
                next.original = None;
                next.position = None;
                self.sources.push(next);
                self.selected = self.sources.len() - 1;
            }
            RemoveSource if len > 1 => {
                self.sources.remove(self.selected);
                self.selected = self.selected.saturating_sub(1);
            }
            Unify => {
                let chosen = source.clone();
                for s in &mut self.sources {
                    let h = &mut s.hook;
                    s.recipient.clone_from(&chosen.recipient);
                    s.message.clone_from(&chosen.message);
                    s.forward = chosen.forward;
                    s.attachments.clone_from(&chosen.attachments);
                    s.model.clone_from(&chosen.model);
                    s.thinking.clone_from(&chosen.thinking);
                    h.handler.clone_from(&chosen.hook.handler);
                    h.prompt = prompt.into();
                    h.asynchronous = chosen.hook.asynchronous;
                }
            }
            Ask(_) | Handler(_) | Recipient(_) | Forward(_) | Attach(..) => {
                let mut next = self.sources.clone();
                for s in &mut next {
                    s.change(d, cmd.clone())?;
                }
                self.sources = next;
            }
            _ => source.change(d, cmd)?,
        }
        Ok(())
    }

    pub(super) fn apply(
        &self,
        d: &Design,
        name: &str,
        prompt: &str,
        delete: bool,
    ) -> Result<Design> {
        ensure!(d == self.base.as_ref(), "草稿已更改，请重新打开规则。");
        let mut next = d.clone();
        // Remove in descending raw position, including other tools in this event.
        let mut originals = self.originals.clone();
        originals.sort_by_key(|h| std::cmp::Reverse(h.index));
        for h in &originals {
            list(&mut next, h)?.remove(h.index);
        }
        if !delete {
            let name = name.trim();
            ensure!(
                !name.is_empty() && !name.contains('\0'),
                "请填写有效的全局规则名称。"
            );
            ensure!(
                self.compatible(),
                "同名声明的处理方式、采样指令或等待方式不一致，无法覆盖。"
            );
            ensure!(
                !next.hooks().iter().any(|h| raw(&next, h)["name"]
                    .as_str()
                    .is_some_and(|n| n.trim() == name)),
                "规则名称已存在，请换一个名称。"
            );
            let stationary = |e: &Edit| {
                e.original.as_ref().is_some_and(|old| {
                    old.event == e.hook.event && scope(old) == e.id && e.position.is_none()
                })
            };
            let vacated: Vec<_> = originals
                .iter()
                .filter(|old| {
                    !self
                        .sources
                        .iter()
                        .any(|s| stationary(s) && s.original.as_ref() == Some(*old))
                })
                .collect();
            let mut pending = vec![];
            for e in &self.sources {
                let h = &e.hook;
                let mut item = e.declaration(d, &next, prompt)?;
                item["name"] = json!(name);
                // Restore retained declarations relative to untouched siblings first.
                // A deleted or relocated earlier source no longer occupies a slot.
                let retained = stationary(e);
                let at = if retained {
                    let index = e.original.as_ref().unwrap().index;
                    let removed_before = vacated
                        .iter()
                        .filter(|old| {
                            old.event == h.event && scope(old) == e.id && old.index < index
                        })
                        .count();
                    Some(index - removed_before)
                } else {
                    e.position
                };
                pending.push((!retained, at, e, item));
            }
            pending.sort_by_key(|(moved, at, _, _)| (*moved, at.unwrap_or(usize::MAX)));
            for (_, at, edit, item) in pending {
                let h = &edit.hook;
                // Defaults run after restoring existing positions so new sources
                // append in form order and respect the closing review.
                let at = at.unwrap_or_else(|| edit.order(&next).1);
                let siblings = list(&mut next, h)?;
                ensure!(
                    !siblings.iter().any(|v| v["name"] == name
                        && v["tool"] == item["tool"]
                        && v["matcher"] == item["matcher"]
                        && (v["target"] == item["target"]
                            || v.get("target").is_none()
                            || item.get("target").is_none())),
                    "触发条件重复或重叠，请更换来源、工具或委派目标。"
                );
                siblings.insert(at.min(siblings.len()), item);
            }
        }
        next.validate()?;
        Ok(next)
    }
}
