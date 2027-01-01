use super::*;

// Match workflow/config/prompt.rs and workflows::reference_spans. ASCII
// sentence punctuation is valid only at the end of a token.
fn mention_boundary(c: char) -> bool {
    c.is_whitespace() || "，。；：？！、（）【】《》「」『』“”‘’…".contains(c)
}

pub fn hook_target(d: &Design, id: &str) -> bool {
    let target = format!("agent:{id}");
    d.hooks().iter().any(|h| h.handler == target)
}

fn toggle_preference(role: &mut Value, id: &str) -> Result<()> {
    let list = role
        .as_object_mut()
        .context("未知角色。")?
        .entry("delegates")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("推荐角色必须是列表。")?;
    if list.iter().any(|v| v == id) {
        list.retain(|v| v != id);
    } else {
        list.push(json!(id));
    }
    Ok(())
}

impl Model {
    pub(super) fn open_role(
        &mut self,
        existing: Option<String>,
        tab: usize,
        source: String,
    ) -> Result<()> {
        let d = self.studio.design()?;
        let new = existing.is_none();
        let id = existing.unwrap_or_else(|| fresh(d, "helper"));
        let role = if new {
            let name = if source.is_empty() {
                ""
            } else {
                self.value(QUERY).trim()
            };
            json!({"name":name,"prompt":"Investigate the assigned question. Return the outcome, supporting evidence and limitations."})
        } else {
            ensure!(d.role(&id).is_object(), "请重新选择角色。");
            d.role(&id).clone()
        };
        let face = if new { 74 } else { d.face(&id) };
        let (body, calls) = relations::split(role["prompt"].as_str().unwrap_or_default());
        self.inputs.extend([
            (NAME, role["name"].as_str().unwrap_or(&id).into()),
            (DESC, setting(&role, "description")),
            (PROMPT, body.into()),
            (ID, id.clone()),
            (MODEL, setting(&role, "model")),
            (QUERY, String::new()),
        ]);
        let summaries = (!new).then(|| {
            (
                d.caption(&id).to_string(),
                d.prompt_summary(&id).to_string(),
            )
        });
        self.studio.inspector = State {
            screen: Screen::Role,
            source,
            advanced: false,
            new,
            entry: id == d.entry(),
            id,
            role,
            face,
            calls,
            tab,
            ..Default::default()
        };
        if let Some((caption, prompt)) = summaries {
            self.localize(DESC, caption);
            self.localize(PROMPT, prompt);
        }
        Ok(())
    }

    pub(in crate::model::studio) fn set_role_tools(&mut self, tools: Option<Value>) -> Result<()> {
        ensure!(
            self.studio.design()?.raw["outcome"] != "reply",
            "仅回复不使用工具。"
        );
        let editor = &mut self.studio.inspector;
        ensure!(editor.screen == Screen::Role, "请先打开角色编辑。");
        let role = editor.role.as_object_mut().context("请重新选择角色。")?;
        match tools {
            Some(tools) => {
                orbita::workflow::capabilities::validate(&tools)?;
                role.insert("tools".into(), tools);
            }
            None => {
                role.remove("tools");
            }
        }
        Ok(())
    }

    pub fn role_thinking_levels(&self) -> &[String] {
        self.editing.role_levels(self.value(MODEL).trim())
    }

    pub fn inspector_prompt(&self) -> String {
        relations::compile(self.authored(PROMPT), &self.studio.inspector.calls)
    }

    pub fn role_projection(&self) -> Result<(Design, String)> {
        let s = &self.studio.inspector;
        let mut d = self.studio.design()?.clone();
        let id = if s.new { self.value(ID).trim() } else { &s.id };
        if s.new {
            ensure!(
                id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                    && !matches!(id, "all" | "constructor" | "prototype" | "__proto__")
                    && d.raw["roles"].get(id).is_none(),
                "请使用唯一的英文角色 ID，以字母或下划线开头。"
            );
        }
        let mut role = s.role.clone();
        let name = self.value(NAME);
        if role.get("name").is_some() || name != id {
            role["name"] = json!(name)
        }
        for (key, input) in [("description", DESC), ("model", MODEL)] {
            let text = self.authored(input);
            if text.trim().is_empty() {
                role.as_object_mut().context("找不到角色。")?.remove(key);
            } else {
                role[key] = json!(text)
            }
        }
        if role["model"] != d.role(id)["model"]
            && let Some(level) = role["thinking"].as_str()
        {
            let levels = self.role_thinking_levels();
            ensure!(
                levels.is_empty() || levels.iter().any(|v| v == level),
                "所选模型不支持当前思考强度，请重新选择或跟随项目。"
            );
        }
        let prompt = self.inspector_prompt();
        if !s.calls.is_empty() {
            ensure!(
                relations::split(&prompt).1.ends_with(&s.calls),
                "请先闭合角色提示词中的代码块，保留末尾的委派说明。"
            );
        }
        role["prompt"] = Value::String(prompt);
        if s.entry {
            d.raw["entry"] = json!(id)
        }
        d.raw["roles"][id] = role;
        for from in &s.incoming_changes {
            toggle_preference(&mut d.raw["roles"][from], id)?;
        }
        if s.new || s.face != d.face(id) {
            d.faces.insert(id.into(), s.face);
        }
        Ok((d, id.into()))
    }

    pub(super) fn accept_role(&mut self) -> Result<()> {
        ensure!(
            !self.value(NAME).trim().is_empty() && !self.value(PROMPT).trim().is_empty(),
            "请填写名称和角色本人的指令。"
        );
        let (d, id) = self.role_projection()?;
        let s = &self.studio.inspector;
        if d.is_web(&id) {
            ensure!(
                !s.entry && !hook_target(&d, &id),
                "公开检索员不能兼任入口或复核人。"
            );
        }
        if s.new && !s.source.is_empty() {
            d.validate()?;
            let (source, role, face, entry) =
                (s.source.clone(), d.role(&id).clone(), s.face, s.entry);
            self.open_call(source, id, Some((role, face)), false)?;
            let s = &mut self.studio.inspector;
            s.custom = true;
            s.entry = entry;
            return Ok(());
        }
        self.finish_inspector(d)
    }

    fn check_remove(&self) -> Result<()> {
        let d = self.studio.design()?;
        let s = &self.studio.inspector;
        ensure!(!s.new && s.id != d.entry(), "不能移除入口角色。");
        for from in d.ids() {
            ensure!(
                from == s.id || !relations::waits(d.role(&from), &s.id),
                "请先在 {} 的委派设置取消对 @{} 的强制等待。",
                d.label(&from),
                s.id
            );
            ensure!(
                from == s.id
                    || !reference_spans(&setting(d.role(&from), "prompt"))
                        .iter()
                        .any(|(_, target)| target == &s.id),
                "请先处理 {} 的指令 roles.{from}.prompt 中的 @{}。",
                d.label(&from),
                s.id
            );
            ensure!(
                from == s.id
                    || !d.role(&from)["delegates"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|v| v == &s.id)),
                "请先从 {} 的推荐列表移除 @{}。",
                d.label(&from),
                s.id
            );
        }
        for h in d.hooks() {
            let raw = rules::raw(d, &h);
            let mentioned = ["prompt", "message"]
                .iter()
                .filter_map(|field| raw[*field].as_str())
                .any(|text| reference_spans(text).iter().any(|(_, id)| id == &s.id));
            if (h.event.global() || h.role != s.id)
                && (h.handler == format!("agent:{}", s.id)
                    || d.hook_filters(&h).any(|id| id == s.id)
                    || d.hook_recipient(&h) == Some(s.id.as_str())
                    || mentioned)
            {
                let field = if h.event.global() {
                    "hooks".into()
                } else {
                    format!("roles.{}.hooks", h.role)
                };
                bail!(
                    "请先解除 {field}.{} 第 {} 条对 @{} 的引用。",
                    h.event.name(),
                    h.index + 1,
                    s.id
                );
            }
        }
        Ok(())
    }

    fn request_web(&mut self) -> Result<()> {
        let (d, id) = self.role_projection()?;
        if !web(&self.studio.inspector.role) {
            ensure!(
                id != d.entry() && !hook_target(&d, &id),
                "入口和规则调用的角色不能兼任检索员。"
            );
        }
        self.studio.inspector.screen = Screen::ConfirmWeb;
        Ok(())
    }

    pub(super) fn edit_role(&mut self, cmd: Command) -> Result<()> {
        use Command::*;
        let d = self.studio.draft.as_ref().context("请先打开草稿。")?;
        let current_id = self.value(ID).trim().to_owned();
        let s = &mut self.studio.inspector;
        ensure!(
            matches!(
                s.screen,
                Screen::Role
                    | Screen::Faces
                    | Screen::Mention
                    | Screen::Delete
                    | Screen::ConfirmWeb
            ),
            "请先打开角色。"
        );
        match cmd {
            Tab(i) => {
                ensure!(i < 3, "请选择有效的角色页。");
                s.tab = i;
                self.set_input(QUERY, String::new());
            }
            Advanced => s.advanced = !s.advanced,
            Model(alias) => self.set_input(MODEL, alias),
            Thinking(level) => {
                ensure!(s.screen == Screen::Role, "请先打开角色设置。");
                if let Some(level) = level {
                    ensure!(
                        self.role_thinking_levels().contains(&level),
                        "所选模型不支持此思考强度。"
                    );
                    self.studio.inspector.role["thinking"] = json!(level);
                } else {
                    s.role
                        .as_object_mut()
                        .context("未知角色。")?
                        .remove("thinking");
                }
            }
            Full => s.full = !s.full,
            Faces | Mention | MentionAt(..) => {
                s.token = if let MentionAt(start, end) = cmd {
                    Some((start, end))
                } else {
                    None
                };
                s.screen = if matches!(cmd, Faces) {
                    Screen::Faces
                } else {
                    Screen::Mention
                };
                self.set_input(QUERY, String::new());
            }
            Face(i) => {
                ensure!(i < avatars::COUNT, "请选择有效头像。");
                s.face = i;
                return self.inspector_command(Back);
            }
            Random => {
                s.face = avatars::pick(d.ids().iter().map(|id| d.face(id)), Some(s.face));
                return self.inspector_command(Back);
            }
            Insert(id) => {
                ensure!(
                    d.role(&id).is_object() || (s.new && current_id == id),
                    "请选择可用的角色。"
                );
                let selection = s.token.take();
                let mut text = self.authored(PROMPT).to_owned();
                let (mut start, end) = selection
                    .filter(|_| text == self.value(PROMPT))
                    .unwrap_or((text.len(), text.len()));
                ensure!(
                    text.get(start..end).is_some(),
                    "指令已变化，请重新选择引用。"
                );
                // Reuse a typed marker at the caret without consuming an
                // email's @. Its presence says nothing about the next word.
                if start == end
                    && let Some(prefix) = text[..start].strip_suffix('@')
                    && prefix
                        .chars()
                        .next_back()
                        .is_none_or(|c| mention_boundary(c) || !c.is_ascii())
                {
                    start -= 1;
                }
                let lead = if start == 0 || text[..start].ends_with(mention_boundary) {
                    ""
                } else {
                    " "
                };
                let rest = &text[end..];
                let after_punctuation = rest.trim_start_matches(['.', ',', ';', ':', '?', '!']);
                // As before, leave room to keep typing when appending a
                // fresh mention. Replacing a marker at EOF needs no padding.
                let tail = if rest.is_empty() && start == end {
                    " "
                } else if after_punctuation.is_empty()
                    || after_punctuation.starts_with(mention_boundary)
                {
                    ""
                } else {
                    " "
                };
                text.replace_range(start..end, &format!("{lead}@{id}{tail}"));
                self.studio.inspector.screen = Screen::Role;
                self.set_input(QUERY, String::new());
                self.set_input(PROMPT, text);
            }
            RemoveToken(at, id) => {
                let mut text = self.value(PROMPT).to_owned();
                ensure!(
                    reference_spans(&text).contains(&(at, id.clone())),
                    "原文已变动，请重新选择标记。"
                );
                text.replace_range(at..at + 1 + id.len(), "");
                self.set_input(PROMPT, text);
            }
            RemoveDirective(index) => {
                s.calls.remove(index);
            }
            Entry => {
                ensure!(
                    s.id != d.entry() && s.source.is_empty() && !web(&s.role),
                    "此角色不能更换入口。"
                );
                s.entry = !s.entry;
            }
            SelfCall(limit) => {
                ensure!(
                    s.screen == Screen::Role && !web(&s.role),
                    "请选择可委派的角色。"
                );
                ensure!(limit <= 3, "连续自调用上限为 3 次。");
                s.role["self_call_limit"] = json!(limit);
            }
            WaitFor(id) => {
                let wait = !relations::waits(&s.role, &id);
                ensure!(
                    !wait || d.role(&id).is_object() || s.new && current_id == id,
                    "请选择可用的角色。"
                );
                relations::set_wait(&mut s.role, &id, wait);
            }
            Prefer(id) => {
                let selected = s.role["delegates"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|v| v == &id));
                ensure!(
                    selected || d.role(&id).is_object() || (s.new && current_id == id),
                    "请选择可用的角色。"
                );
                toggle_preference(&mut s.role, &id)?;
            }
            Incoming(from) => {
                ensure!(
                    s.source.is_empty()
                        && d.role(&from).is_object()
                        && from != current_id
                        && !d.is_web(&from),
                    "请选择可发起委派的其他角色。"
                );
                if !s.incoming_changes.remove(&from) {
                    s.incoming_changes.insert(from);
                }
            }
            Web => self.request_web()?,
            ConfirmWeb => {
                ensure!(s.screen == Screen::ConfirmWeb, "请先确认范围。");
                if web(&s.role) {
                    s.role
                        .as_object_mut()
                        .context("未知角色。")?
                        .remove("web_search");
                    set_cited(&mut s.role, false);
                } else {
                    s.role["web_search"] = json!(true);
                    s.role.as_object_mut().unwrap().remove("self_call_limit");
                }
                s.screen = Screen::Role;
            }
            Citations => {
                ensure!(web(&s.role), "请先确认公开检索范围。");
                let on = !cited(&s.role);
                set_cited(&mut s.role, on);
            }
            Delete => {
                self.check_remove()?;
                self.studio.inspector.screen = Screen::Delete;
            }
            ConfirmDelete => {
                self.check_remove()?;
                let s = &self.studio.inspector;
                ensure!(s.screen == Screen::Delete, "请先确认删除。");
                let mut next = self.studio.design()?.clone();
                next.raw["roles"]
                    .as_object_mut()
                    .context("未找到角色池。")?
                    .remove(&s.id);
                next.faces.remove(&s.id);
                self.finish_inspector(next)?;
            }
            _ => bail!("请重新打开角色编辑器。"),
        }
        Ok(())
    }
}
