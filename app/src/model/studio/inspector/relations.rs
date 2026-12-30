use super::*;

pub const PUBLIC: &str =
    "a standalone public question without local files, private links or conversation history";

#[derive(Clone, Debug, PartialEq)]
pub struct Directive {
    pub id: String,
    pub when: String,
    pub result: String,
    pub material: String,
}

pub fn directive(id: &str, when: &str, result: &str, material: &str) -> String {
    format!("When {when}, consider asking @{id} for help. Share only {material}. Ask for {result}.")
}
impl Directive {
    pub fn line(&self) -> String {
        directive(&self.id, &self.when, &self.result, &self.material)
    }
}

fn parse_directive(line: &str) -> Option<Directive> {
    let (when, line) = line
        .strip_prefix("When ")?
        .split_once(", consider asking @")?;
    let (id, line) = line.split_once(" for help. Share only ")?;
    let (material, result) = line.strip_suffix('.')?.split_once(". Ask for ")?;
    if [when, id, material, result]
        .iter()
        .any(|s| s.is_empty() || s.contains(['\n', '\r']))
    {
        return None;
    }
    Some(Directive {
        id: id.into(),
        when: when.into(),
        material: material.into(),
        result: result.into(),
    })
}

// The app only owns complete generated lines at the end of a prompt. A line
// inside a Markdown code block, or edited freehand, stays part of the body.
pub fn split(prompt: &str) -> (&str, Vec<Directive>) {
    let mut body = prompt;
    let mut calls = vec![];
    let spans = reference_spans(prompt);
    while let Some((before, line)) = body.rsplit_once('\n') {
        let Some(call) = parse_directive(line) else {
            break;
        };
        let at = before.len() + 1 + "When ".len() + call.when.len() + ", consider asking ".len();
        if !spans
            .iter()
            .any(|(offset, id)| *offset == at && *id == call.id)
        {
            break;
        }
        calls.push(call);
        body = before;
    }
    calls.reverse();
    (body, calls)
}

pub fn suggestion(prompt: &str, id: &str) -> Option<Directive> {
    split(prompt).1.into_iter().find(|v| v.id == id)
}

pub(super) fn compile(body: &str, calls: &[Directive]) -> String {
    let mut text = body.to_owned();
    for c in calls {
        text.push('\n');
        text.push_str(&c.line())
    }
    text
}

impl Design {
    pub fn directives(&self, id: &str) -> Vec<Directive> {
        split(self.role(id)["prompt"].as_str().unwrap_or_default()).1
    }

    pub(in crate::model::studio) fn set_directives(
        &mut self,
        id: &str,
        calls: &[Directive],
    ) -> Result<()> {
        let original = self.role(id)["prompt"]
            .as_str()
            .context("未找到来源指令。")?;
        let body = split(original).0;
        let prompt = compile(body, calls);
        let (remaining, parsed) = split(&prompt);
        ensure!(
            remaining == body && parsed == calls,
            "请使用单行内容并检查原文中的代码块和角色引用。"
        );
        self.raw["roles"][id]["prompt"] = Value::String(prompt);
        Ok(())
    }
}

pub fn call_when(d: &Design, from: &str, to: &str) -> Option<String> {
    Some(suggestion(d.role(from)["prompt"].as_str()?, to)?.when)
}
pub fn set_call_when(d: &mut Design, from: &str, to: &str, when: &str) -> Result<()> {
    let mut calls = d.directives(from);
    let call = calls
        .iter_mut()
        .find(|v| v.id == to)
        .context("手写引用请在角色指令中修改。")?;
    call.when = when.into();
    ensure!(
        !when.trim().is_empty() && parse_directive(&call.line()).as_ref() == Some(call),
        "请填写一行委派条件。"
    );
    d.set_directives(from, &calls)
}

pub(super) fn waits(role: &Value, id: &str) -> bool {
    role["wait_for"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v == id))
}

pub(super) fn set_wait(role: &mut Value, id: &str, wait: bool) {
    if waits(role, id) == wait {
        return;
    }
    if wait {
        if let Some(ids) = role["wait_for"].as_array_mut() {
            ids.push(json!(id));
        } else {
            role["wait_for"] = json!([id]);
        }
    } else if let Some(ids) = role["wait_for"].as_array_mut() {
        ids.retain(|v| v != id);
        if ids.is_empty() {
            role.as_object_mut().unwrap().remove("wait_for");
        }
    }
}

fn source(d: &Design, id: &str) -> Result<()> {
    ensure!(d.raw["roles"].get(id).is_some(), "未找到来源角色。");
    Ok(())
}

impl Model {
    pub(super) fn open_connect(&mut self, id: String) -> Result<()> {
        source(self.studio.design()?, &id)?;
        self.studio.inspector = State {
            screen: Screen::Connect,
            source: id,
            ..Default::default()
        };
        self.set_input(QUERY, String::new());
        Ok(())
    }

    pub(super) fn bundle(&mut self, kind: &str) -> Result<()> {
        let from = self.studio.inspector.source.clone();
        let d = self.studio.design()?;
        source(d, &from)?;
        let public = kind == "web";
        match kind {
            "code" | "review" => return self.open_delivery(from, kind == "code" || d.code(), None),
            "research" | "web" => (),
            _ => bail!("未找到此组合。"),
        }
        let existing = d.ids().into_iter().find(|id| {
            if public {
                d.is_web(id)
            } else {
                id == "research" && !d.is_web(id)
            }
        });
        if let Some(id) = existing {
            return self.open_call(from, id, None, public);
        }
        let role = if public {
            json!({"name":"公开检索员","description":"Verify public evidence with independent web searches.",
                   "prompt":"Research only the standalone public question. Return verified findings and HTTPS links from this search. Do not use private information.",
                   "web_search":true})
        } else {
            super::super::research_template()
        };
        self.open_call(
            from,
            fresh(d, kind),
            Some((role, if public { 51 } else { 113 })),
            public,
        )
    }

    pub(super) fn open_call(
        &mut self,
        from: String,
        id: String,
        new: Option<(Value, usize)>,
        bundle: bool,
    ) -> Result<()> {
        let d = self.studio.design()?;
        source(d, &from)?;
        ensure!(!d.is_web(&from), "公开检索角色不能发起委派。");
        let creating = new.is_some();
        let (role, face) = if let Some(target) = new {
            target
        } else {
            ensure!(d.raw["roles"].get(&id).is_some(), "未找到目标角色。");
            (d.role(&id).clone(), d.face(&id))
        };
        let wait = waits(d.role(&from), &id);
        let prompt = setting(d.role(&from), "prompt");
        let (body, calls) = split(&prompt);
        let current = calls.iter().find(|c| c.id == id);
        let handwritten = reference_spans(body)
            .iter()
            .any(|(_, target)| *target == id);
        let public = web(&role);
        let (when, result, material) = if public {
            (
                "public sources need verification",
                "verified findings and source links from this search",
                PUBLIC,
            )
        } else if id == "research" {
            (
                "the evidence needs verification",
                "findings, evidence and open questions",
                "the question and necessary context",
            )
        } else {
            (
                "specialist input is needed",
                "the outcome and supporting evidence",
                "the question and necessary context",
            )
        };
        self.inputs.extend([
            (WHEN, current.map_or(when, |c| &c.when).into()),
            (RESULT, current.map_or(result, |c| &c.result).into()),
            (
                MATERIAL,
                if public {
                    PUBLIC
                } else {
                    current.map_or(material, |c| &c.material)
                }
                .into(),
            ),
            (RAW, body.into()),
        ]);
        self.studio.inspector = State {
            screen: Screen::Call,
            wait,
            source: from,
            id,
            role,
            face,
            new: creating,
            web_bundle: bundle,
            handwritten,
            existing: current.is_some(),
            ..Default::default()
        };
        for key in [WHEN, RESULT, MATERIAL] {
            self.localize(
                key,
                super::super::directive_label(self.value(key)).to_owned(),
            );
        }
        self.studio.inspector.preview = self.proposed_prompt().ok();
        Ok(())
    }

    pub fn proposed_prompt(&self) -> Result<String> {
        let s = &self.studio.inspector;
        let d = self.studio.design()?;
        let old = setting(d.role(&s.source), "prompt");
        let (original, mut calls) = split(&old);
        let body = if s.handwritten {
            self.value(RAW)
        } else {
            original
        };
        ensure!(!body.trim().is_empty(), "请保留来源角色本人的工作指令。");
        if s.remove {
            if s.disconnect {
                calls.retain(|c| c.id != s.id);
            } else if let Some(i) = calls.iter().position(|c| c.id == s.id) {
                calls.remove(i);
            }
        } else {
            let call = Directive {
                id: s.id.clone(),
                when: self.authored(WHEN).into(),
                result: self.authored(RESULT).into(),
                material: if web(&s.role) {
                    PUBLIC
                } else {
                    self.authored(MATERIAL)
                }
                .into(),
            };
            ensure!(
                [&call.when, &call.material, &call.result]
                    .iter()
                    .all(|x| !x.trim().is_empty())
                    && parse_directive(&call.line()).as_ref() == Some(&call),
                "请分别用一行写明委派条件、交付内容和材料。"
            );
            if let Some(current) = calls.iter_mut().find(|v| v.id == s.id) {
                *current = call
            } else {
                calls.push(call)
            }
        }
        let proposed = compile(body, &calls);
        ensure!(
            split(&proposed).1 == calls,
            "请检查原文中的代码块和角色引用。"
        );
        Ok(proposed)
    }

    pub(super) fn accept_call(&mut self) -> Result<()> {
        let s = &self.studio.inspector;
        let mut next = self.studio.design()?.clone();
        source(&next, &s.source)?;
        if s.remove && !s.existing {
            ensure!(
                !reference_spans(self.value(RAW))
                    .iter()
                    .any(|(_, id)| id == &s.id),
                "请先在原文中处理手写的 @{} 和相关语句。",
                s.id
            );
        }
        let prompt = self.proposed_prompt()?;
        // A click after typing captures the text. Do not accept a diff that
        // was rendered before the last edit.
        if s.preview.as_deref() != Some(prompt.as_str()) {
            self.studio.inspector.preview = Some(prompt);
            self.studio.inspector.refreshed = true;
            return Ok(());
        }
        if s.new && !s.remove {
            ensure!(next.raw["roles"].get(&s.id).is_none(), "角色 ID 已被使用。");
            next.raw["roles"][&s.id] = s.role.clone();
            next.faces.insert(s.id.clone(), s.face);
        }
        if s.web_bundle && !s.remove {
            ensure!(next.is_web(&s.id), "此角色尚未启用公开检索。");
            set_cited(&mut next.raw["roles"][&s.id], true);
        }
        let role = &mut next.raw["roles"][&s.source];
        if s.disconnect {
            ensure!(
                !reference_spans(&prompt).iter().any(|(_, id)| id == &s.id),
                "其他委派说明仍引用 @{}，请先处理相关语句。",
                s.id
            );
            if let Some(ids) = role.get_mut("delegates").and_then(Value::as_array_mut) {
                ids.retain(|id| id != &s.id);
            }
            set_wait(role, &s.id, false);
            if s.source == s.id {
                role["self_call_limit"] = json!(0);
            }
        } else if !s.remove {
            if s.source == s.id
                && let Some(limit) = s.role.get("self_call_limit")
            {
                role["self_call_limit"] = limit.clone();
            }
            set_wait(role, &s.id, s.wait);
        }
        role["prompt"] = json!(prompt);
        self.finish_inspector(next)
    }
}
