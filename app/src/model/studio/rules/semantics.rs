use super::{Design, Edit, Event};
use anyhow::{Context, Result};
use orbita::workflow::semantics::{self, Action, Field, Source, Stage};
use serde_json::{Value, json};

// Existing plans can still subscribe to checklist updates. New rules use
// the 15 public triggers, independently of other locally registered tools.
pub fn trigger_allowed(name: &str, event: Event) -> bool {
    name != "update_plan" && registered(name, event)
}
pub(super) fn registered(name: &str, event: Event) -> bool {
    let stage = match event {
        Event::BeforeTool => Stage::Before,
        Event::AfterTool => Stage::After,
        _ => return false,
    };
    semantics::catalog()
        .ok()
        .and_then(|c| c.get(name))
        .is_some_and(|tool| tool.triggers.contains(&stage))
}
pub(super) fn declared(name: &str, action: Action) -> bool {
    semantics::catalog().is_ok_and(|c| c.get(name).and_then(|t| t.action) == Some(action))
}
pub fn tool_label(name: &str) -> String {
    semantics::catalog()
        .ok()
        .and_then(|c| c.get(name))
        .map(|t| t.label.clone())
        .unwrap_or_else(|| "其他本地工具".into())
}
pub fn operator_label(op: &str) -> &'static str {
    match op {
        "equals" => "是",
        "not_equals" => "不是",
        "contains" => "包含",
        "starts_with" => "开头是",
        "ends_with" => "结尾是",
        "greater_than" => "大于",
        "less_than" => "小于",
        _ => "不可用",
    }
}
pub fn condition_text(d: &Design, fields: &[FieldChoice], condition: &Value) -> String {
    let Some(field) = fields.iter().find(|f| f.supports(condition)) else {
        return "当前触发时机或工具不支持此条件".into();
    };
    format!(
        "{} {} {}",
        field.label,
        operator_label(condition["op"].as_str().unwrap_or_default()),
        field.display(d, &condition["value"])
    )
}

pub struct FieldChoice {
    pub key: String,
    pub group: &'static str,
    pub label: String,
    pub ops: Vec<String>,
    pub field: &'static Field,
}
impl FieldChoice {
    pub fn is_result(&self) -> bool {
        matches!(self.field.source, Source::Outcome | Source::Receipt)
    }

    pub fn supports(&self, condition: &Value) -> bool {
        condition["field"] == self.key
            && self.ops.iter().any(|op| condition["op"] == *op)
            && self.field.reference(&condition["value"]).is_some()
    }

    pub fn parse_integer_id(&self, text: &str) -> Result<Value> {
        self.field
            .integer_alternative(text)
            .context("请填写整数。需要保留前导零时，请按文字添加。")
    }

    pub fn parse(&self, text: &str) -> Result<Value> {
        let value = match self.field.schema["type"].as_str() {
            Some("boolean") => json!(text.parse::<bool>().context("请选择是或否。")?),
            Some("integer" | "number") => {
                Value::Number(text.trim().parse().context("请填写数字。")?)
            }
            _ => json!(text),
        };
        self.field
            .reference(&value)
            .context("请检查比较值的类型、范围和长度。")?;
        Ok(value)
    }
    pub fn display(&self, d: &super::Design, value: &Value) -> String {
        let raw = value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string());
        if self.field.has_integer_alternative() {
            let kind = if value.is_number() {
                "数字"
            } else {
                "文字"
            };
            return format!("{raw}（{kind}）");
        }
        let options = self.options(d);
        if options.is_empty() {
            return raw;
        }
        options
            .into_iter()
            .find(|(v, _)| *v == raw)
            .map(|(_, t)| t)
            .unwrap_or_else(|| "原选项不可用".into())
    }
    pub fn options(&self, d: &super::Design) -> Vec<(String, String)> {
        if self.field.editor == semantics::Editor::Role {
            return d
                .ids()
                .into_iter()
                .map(|id| (id.clone(), d.label(&id).to_owned()))
                .collect();
        }
        if self.field.schema["type"] == "boolean" {
            return vec![("true".into(), "是".into()), ("false".into(), "否".into())];
        }
        self.field.schema["enum"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| {
                (
                    s.into(),
                    match s {
                        "queued" => "已排队",
                        "steer" => "当前轮处理",
                        "recorded" => "已记录",
                        "staged" => "已预留",
                        "started" => "已启动",
                        "messages" => "消息",
                        "todos" => "待办清单",
                        "result" => "成果",
                        "pending" => "待开始",
                        "running" => "运行中",
                        "waiting" => "等待中",
                        "working" => "进行中",
                        "waiting_for_children" => "等待子任务",
                        "waiting_for_parent" => "等待父任务",
                        "result_available" => "已有结果",
                        "completed" => "已完成",
                        "async" => "异步",
                        "wait" => "等待",
                        "succeeded" => "成功",
                        "failed" => "失败",
                        "cancelled" => "已取消",
                        s => s,
                    }
                    .into(),
                )
            })
            .collect()
    }
}
impl Edit {
    pub fn fields(&self) -> Vec<FieldChoice> {
        fields(self.hook.event, &self.hook.tool)
    }
}
pub fn fields(event: Event, tool: &str) -> Vec<FieldChoice> {
    let stage = match event {
        Event::BeforeTool => Stage::Before,
        Event::AfterTool => Stage::After,
        _ => return vec![],
    };
    let Some(tool) = semantics::catalog().ok().and_then(|c| c.get(tool)) else {
        return vec![];
    };
    let mut result = vec![];
    for (source, label) in [
        (Source::Context, "上下文"),
        (Source::Input, "调用参数"),
        (Source::Outcome, "执行结果"),
        (Source::Receipt, "执行结果"),
    ] {
        let Some(fields) = tool.fields(stage, source) else {
            continue;
        };
        for (name, field) in fields {
            if field.operators().is_empty()
                || matches!(field.schema["type"].as_str(), Some("array" | "object"))
            {
                continue;
            }
            let ops = field
                .operators()
                .iter()
                .map(|op| json!(op).as_str().unwrap().into())
                .collect();
            result.push(FieldChoice {
                key: format!("{}.{name}", json!(source).as_str().unwrap()),
                group: label,
                label: if label == field.label {
                    label.to_owned()
                } else {
                    format!("{label} · {}", field.label)
                },
                field,
                ops,
            });
        }
    }
    result
}
