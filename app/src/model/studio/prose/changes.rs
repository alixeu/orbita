use super::{Design, Result, Stamp, Target, Value, ensure};
use crate::model::studio::{
    directive_label,
    inspector::{call_when, set_call_when, split_prompt},
};
use anyhow::{Context, bail};
use orbita_app::engine::workflows::Workflow;
use serde_json::json;

pub struct Change {
    pub title: String,
    pub before: String,
    pub after: String,
    path: Vec<String>,
    value: Value,
}

fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

// Each patch replaces one field. An ordered event array is a single field:
// presenting moves as independent inserts and deletes would shift later indices.
impl Change {
    fn field(title: String, path: &[&str], before: &Value, after: &Value) -> Self {
        let describe = |value: &Value| {
            let ["roles", _, field] = path else {
                return display(value);
            };
            if *field == "wait_for" && value.as_array().is_none_or(Vec::is_empty) {
                return "不强制等待".into();
            }
            if *field == "delegates" {
                return match value {
                    Value::Null => "未设置推荐角色".into(),
                    Value::Array(ids) if ids.is_empty() => "无推荐角色".into(),
                    Value::Array(ids) if ids.iter().all(Value::is_string) => {
                        let targets = ids
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|id| format!("@{id}"))
                            .collect::<Vec<_>>();
                        format!("推荐委派给 {}", targets.join("、"))
                    }
                    _ => display(value),
                };
            }
            display(value)
        };
        Self {
            title,
            before: describe(before),
            after: describe(after),
            path: path.iter().map(|key| key.to_string()).collect(),
            value: after.clone(),
        }
    }

    pub(super) fn apply(&self, design: &Design) -> Result<Design> {
        let mut next = design.clone();
        let (last, path) = self.path.split_last().context("未找到要修改的字段。")?;
        let mut node = &mut next.raw;
        for key in path {
            node = &mut node[key];
        }
        if self.value.is_null() {
            node.as_object_mut().context("字段已失效。")?.remove(last);
        } else {
            node[last] = self.value.clone();
        }
        if path == ["roles"] && !self.value.is_null() {
            let face = crate::avatars::pick(next.faces.values().copied(), None);
            next.faces.insert(last.clone(), face);
        }
        ensure!(next.raw != design.raw, "当前字段没有变化。");
        Workflow::from_text(&next.raw.to_string())
            .context("这项修改还不能单独生效。请先确认依赖的角色或修正引用。")?;
        Ok(next)
    }
}

fn call_change(base: &Design, from: &str, to: &str, when: &str) -> Result<Change> {
    let before = call_when(base, from, to).context("此处是手写引用，请在角色指令中编辑。")?;
    ensure!(
        before != when && directive_label(&before) != directive_label(when),
        "委派时机没有变化。"
    );
    let mut next = base.clone();
    set_call_when(&mut next, from, to, when)?;
    Ok(Change {
        title: format!("{} → {} · 仅修改委派时机", base.label(from), base.label(to)),
        before: directive_label(&before).to_owned(),
        after: directive_label(when).to_owned(),
        path: vec!["roles".into(), from.into(), "prompt".into()],
        value: next.role(from)["prompt"].clone(),
    })
}

pub(super) fn negative(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace('’', "'");
    let compact = lower.split_whitespace().collect::<String>();
    const NEGATIONS: &str = "不要 不再 不用 禁止 移除 取消 删除 去掉 关掉 关闭 无需 别 不应 不能 不想 不加 不允许 不许 不必 不增加 不新增 不添加 不采样 避免 停用 禁用 拒绝 撤销 勿 不希望 不可以 不准 并非 不做 不启用 不改 不修改 不打算 不考虑 不安排 不引入 不接入 不创建 不使用 不需 暂缓 放弃 删掉 去除 反对 不要求 不请 不联网";
    const ENGLISH: &str = "no never not don't dont cannot without avoid remove delete disable cancel stop skip exclude";
    NEGATIONS
        .split_whitespace()
        .any(|word| compact.contains(word))
        || lower
            .split(|c: char| !c.is_ascii_alphabetic() && c != '\'')
            .any(|word| ENGLISH.split_whitespace().any(|v| v == word))
}

fn condition(text: &str) -> Option<&str> {
    let text = text
        .split_once("改成")
        .or_else(|| text.split_once("改为"))
        .map_or(text, |(_, s)| s)
        .trim();
    if ![
        "时", "才", "如果", "缺少", "不足", "仅在", "条件", "when ", "if ",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        return None;
    }
    let mut value = text.trim_start_matches("只在").trim_start_matches("仅在");
    for suffix in [
        "请他",
        "找他",
        "叫他",
        "请她",
        "找她",
        "请它",
        "请这位",
        "请该角色",
        "让他",
        "请调研员",
        "请检索员",
    ] {
        if let Some((s, _)) = value.split_once(suffix) {
            value = s.trim_end_matches('才');
        }
    }
    value = value.trim_end_matches(['。', '，', ',', ' ']).trim();
    match value {
        "" => None,
        "资料不足时" | "资料不足" => Some("the available information is insufficient"),
        "需核实证据时" => Some("the evidence needs verification"),
        other => Some(other),
    }
}

fn positive(fragment: &str, nouns: &[&str]) -> bool {
    let s = fragment
        .trim()
        .trim_start_matches("请")
        .trim_start_matches("再");
    ["增加", "新增", "添加", "加入", "加", "add "]
        .iter()
        .filter_map(|verb| s.strip_prefix(verb))
        .any(|s| {
            nouns.iter().any(|noun| {
                s.strip_suffix(noun).is_some_and(|n| {
                    matches!(
                        n.trim(),
                        "" | "一个"
                            | "一名"
                            | "一位"
                            | "一次"
                            | "一条"
                            | "计划更新后的"
                            | "更新计划后异步"
                            | "a"
                            | "one"
                    )
                })
            })
        })
}

pub(super) fn local(stamp: &Stamp) -> Result<(Vec<Change>, String)> {
    let d = &stamp.base;
    let input = stamp.text.trim();
    let mut entries = vec![];
    let mut reasons = vec![];
    if negative(input) {
        return Ok((
            entries,
            "没有生成新增建议。删除或停用请直接编辑对应角色或规则，原稿保持不变。".into(),
        ));
    }
    if let Target::Call(from, to) = &stamp.target {
        let Some(when) = condition(input) else {
            return Ok((
                entries,
                "修改范围限于委派时机，请说明何时需要这位角色。".into(),
            ));
        };
        match call_change(d, from, to, when) {
            Ok(item) => entries.push(item),
            Err(e) => reasons.push(e.to_string()),
        }
    } else {
        let id = match &stamp.target {
            Target::Role(id) => id.as_str(),
            Target::Workflow => d.entry(),
            _ => bail!("原修改范围已失效，请重新选择。"),
        };
        let role = d.role(id);
        let mut sample = false;
        let mut research = false;
        let clauses = if matches!(stamp.target, Target::Role(_)) {
            // Punctuation and line breaks may be part of the requested prompt.
            vec![input]
        } else {
            input
                .split(['，', ',', '、', '。', '\n', ';', '；', '并'])
                .collect()
        };
        for clause in clauses.into_iter().filter(|s| !s.trim().is_empty()) {
            let text = clause.trim();
            let intent = text
                .trim_end_matches(['。', '！', '!', '.'])
                .to_ascii_lowercase();
            if stamp.target == Target::Workflow
                && positive(&intent, &["调研员", "研究员", "researcher"])
            {
                research = true;
            } else if positive(&intent, &["采样", "检查遗漏", "sample"]) && !d.is_web(id) {
                sample = true;
            } else if let Target::Role(_) = &stamp.target
                && let Some((key, label, after)) = [
                    ("说明", "description", "选人说明"),
                    ("指令", "prompt", "角色指令"),
                    ("名称", "name", "显示名"),
                ]
                .into_iter()
                .find_map(|(prefix, key, label)| {
                    let rest = text.strip_prefix(prefix)?;
                    let after = rest
                        .strip_prefix("改成")
                        .or_else(|| rest.strip_prefix("改为"))
                        .or_else(|| rest.strip_prefix('：'))?
                        .trim();
                    (!after.is_empty()).then_some((key, label, after))
                })
            {
                if !entries
                    .iter()
                    .any(|c| c.path.last().is_some_and(|s| s == key))
                    && role[key] != after
                {
                    let mut value = after.to_owned();
                    if key == "prompt" {
                        let original = role["prompt"].as_str().unwrap_or_default();
                        // Preserve generated paths, duplicate targets and the author's order.
                        let (body, _) = split_prompt(original);
                        let plain = if id == d.entry() {
                            super::FileKind::without_paths(body)
                        } else {
                            body
                        };
                        let suffix = &original[plain.len()..];
                        if !value.ends_with(suffix) {
                            value.push_str(suffix);
                        }
                    }
                    entries.push(Change::field(
                        format!("{} · {label}", d.label(id)),
                        &["roles", id, key],
                        &role[key],
                        &json!(value),
                    ));
                } else {
                    reasons.push(format!("{label}重复或没有变化。"));
                }
            } else {
                reasons.push(format!("未识别或超出范围 · {text}"));
            }
        }
        if research {
            let id = std::iter::once("research".to_owned())
                .chain((2..).map(|i| format!("research{i}")))
                .find(|id| d.raw["roles"].get(id).is_none())
                .unwrap();
            let after = super::super::research_template();
            entries.push(Change::field(
                format!("加入角色池 · @{id}"),
                &["roles", &id],
                &Value::Null,
                &after,
            ));
        }
        if sample {
            let before = &role["hooks"]["after_tool"];
            let mut list = before.as_array().cloned().unwrap_or_default();
            let rule = json!({"handler":"sample","tool":"update_plan","async":true,"prompt":"Check the updated plan for missing acceptance criteria and report any omissions."});
            if list.contains(&rule) {
                reasons.push("已有相同的计划采样规则。".into());
            } else {
                list.push(rule);
                entries.push(Change::field(
                    format!("{} · 更新计划后异步采样", d.label(id)),
                    &["roles", id, "hooks", "after_tool"],
                    before,
                    &Value::Array(list),
                ));
            }
        }
    }
    if entries.is_empty() && reasons.is_empty() {
        reasons.push("请说明要修改的角色字段或规则。".into());
    }
    Ok((entries, reasons.join("\n")))
}

pub(super) fn projected(stamp: &Stamp, raw: &Value) -> Result<(Vec<Change>, String)> {
    let d = &stamp.base;
    let proposed = Design::new(raw.clone());
    let mut out = vec![];
    let mut skipped = vec![];
    if let Target::Call(from, to) = &stamp.target {
        let Some(when) = call_when(&proposed, from, to) else {
            bail!("模型未保留这条委派的格式。原稿未改动。")
        };
        let item = call_change(d, from, to, &when)?;
        if item.apply(d)?.raw != *raw {
            skipped.push("已忽略委派时机以外的改动。".to_owned());
        }
        return Ok((vec![item], skipped.join("\n")));
    }
    if d.raw["entry"] != raw["entry"] {
        skipped.push("入口变更请在角色面板确认。".into());
    }
    let whole = stamp.target == Target::Workflow;
    if raw["name"] != d.raw["name"] {
        if whole {
            out.push(Change::field(
                "工作流名称".into(),
                &["name"],
                &d.raw["name"],
                &raw["name"],
            ));
        } else {
            skipped.push("工作流名称".into());
        }
    }
    for id in proposed.ids() {
        if d.role(&id).is_null() {
            if whole {
                out.push(Change::field(
                    format!("新增角色 · @{id}"),
                    &["roles", &id],
                    &Value::Null,
                    proposed.role(&id),
                ));
            } else {
                skipped.push(format!("@{id}"));
            }
        }
    }
    for id in d.ids() {
        let role = d.role(&id);
        let after = proposed.role(&id);
        if after == role {
            continue;
        }
        if after.is_null() || !whole && stamp.target != Target::Role(id.clone()) {
            skipped.push(format!("@{id}"));
            continue;
        }
        // Omission clears preferred links. An explicit null is malformed.
        ensure!(
            !after.get("delegates").is_some_and(Value::is_null),
            "推荐角色必须是列表。使用空列表清除推荐。"
        );
        for (key, label) in [
            ("name", "显示名"),
            ("description", "选人说明"),
            ("prompt", "角色指令"),
            ("model", "模型"),
            ("web_search", "公开检索"),
            ("delegates", "推荐角色"),
            ("wait_for", "强制等待"),
        ] {
            if key == "wait_for" {
                ensure!(
                    !after.get(key).is_some_and(Value::is_null),
                    "{key} 不能为 null。"
                );
                if role.get(key).is_some() && after.get(key).is_none() {
                    skipped.push(format!("@{id} · {label} 未提供，保留原设置"));
                    continue;
                }
            }
            if role[key] != after[key] {
                out.push(Change::field(
                    format!("@{id} · {label}"),
                    &["roles", &id, key],
                    &role[key],
                    &after[key],
                ));
            }
        }
        events(&mut out, &["roles", &id], role, after);
    }
    if whole {
        events(&mut out, &[], &d.raw, raw);
    } else if d.raw["hooks"] != raw["hooks"] {
        skipped.push("全局规则".into());
    }
    let warning = if !skipped.is_empty() {
        format!("已忽略超出范围的改动或角色删除 · {}", skipped.join("、"))
    } else if out.is_empty() {
        "所选范围内没有变化。".into()
    } else {
        String::new()
    };
    Ok((out, warning))
}

fn events(out: &mut Vec<Change>, scope: &[&str], before: &Value, after: &Value) {
    for event in orbita_app::engine::workflows::Event::ALL {
        let name = event.name();
        let from = &before["hooks"][name];
        let to = &after["hooks"][name];
        if from == to {
            continue;
        }
        let mut path = scope.to_vec();
        path.extend(["hooks", name]);
        let owner = scope
            .last()
            .map_or_else(|| "全局".to_owned(), |id| format!("@{id}"));
        out.push(Change::field(format!("{owner} · {name}"), &path, from, to));
    }
}
