use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    source: Provider,
    label: String,
    description: String,
    effect: Effect,
    #[serde(default)]
    triggers: Vec<Stage>,
    action: Option<Action>,
    #[serde(default)]
    inputs: Vec<(String, String, Editor)>,
    #[serde(default)]
    receipts: Vec<(String, String, Kind)>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Path,
    Task,
    Session,
    Role,
    Identifier,
    Count,
    Flag,
    Private,
    Reservation,
    Mode,
    MessageId,
    Delivery,
    State,
    TaskStatus,
    View,
    Version,
    Outcome,
    Notification,
    Event,
    Local,
}

// Only these host scalar receipts may be compared or forwarded. A new YAML
// declaration must never make an error, token or result body transferable.
fn permitted(tool: &str, key: &str, kind: Kind) -> bool {
    matches!(
        (tool, key, kind),
        (_, _, Kind::Private)
            | ("notify_local", "state", Kind::Notification)
            | ("notify_local", "id", Kind::Identifier)
            | ("notify_local", "event", Kind::Event)
            | ("notify_local", "target", Kind::Local)
            | ("delegate_task", "mode", Kind::Mode)
            | ("delegate_task", "status", Kind::Reservation)
            | ("delegate_task", "thread_id", Kind::Session)
            | ("delegate_task", "recorded" | "should_yield", Kind::Flag)
            | (
                "delegate_task" | "task_status" | "task_cancel",
                "task_id",
                Kind::Task
            )
            | ("task_status", "status", Kind::TaskStatus)
            | ("task_status", "role", Kind::Role)
            | ("task_status", "work_state", Kind::State)
            | ("task_cancel", "status", Kind::State)
            | (
                "thread_read" | "thread_list",
                "next_offset" | "offset" | "total",
                Kind::Count
            )
            | ("thread_read", "thread_id", Kind::Session)
            | ("thread_read", "view", Kind::View)
            | ("thread_read", "version", Kind::Version)
            | ("thread_send", "to", Kind::Session)
            | ("thread_send", "message_id", Kind::MessageId)
            | ("thread_send", "delivery", Kind::Delivery)
            | ("request_decision", "request_id", Kind::Identifier)
            | ("request_decision", "waiting", Kind::Flag)
            | ("orchestrator_capabilities", "role", Kind::Role)
    )
}

fn output(label: String, source: Source, kind: Kind) -> Field {
    let (editor, schema) = match kind {
        Kind::Path => (Editor::Path, json!({"type":"string"})),
        Kind::Local => (Editor::Choice, local_notification().target.clone()),
        Kind::Notification => (
            Editor::Choice,
            json!({"type":"string","enum":local_notification().receipt_states}),
        ),
        Kind::Event => (
            Editor::Choice,
            json!({"type":"string","enum":local_notification().host_events}),
        ),
        Kind::Task => (Editor::Task, json!({"type":"string"})),
        Kind::Session => (Editor::Session, json!({"type":"string"})),
        Kind::Role => (Editor::Role, json!({"type":"string"})),
        Kind::Identifier => (Editor::Identifier, json!({"type":"string"})),
        Kind::Version => (Editor::Identifier, json!({"type":["integer","string"]})),
        Kind::View => (
            Editor::Choice,
            json!({"type":"string","enum":["messages","todos","result"]}),
        ),
        Kind::TaskStatus => (
            Editor::Choice,
            json!({"type":"string","enum":["pending","running","waiting","completed","cancelled","failed"]}),
        ),
        Kind::Count => (Editor::Number, json!({"type":"integer","minimum":0})),
        Kind::Flag => (Editor::Toggle, json!({"type":"boolean"})),
        Kind::Private => (Editor::ReadOnly, Value::Null),
        Kind::Mode => (
            Editor::Choice,
            json!({"type":"string","enum":["async","wait"]}),
        ),
        Kind::MessageId => (Editor::Identifier, json!({"type":"integer","minimum":1})),
        Kind::Reservation => (Editor::Choice, json!({"type":"string","enum":["staged"]})),
        Kind::Delivery => (
            Editor::Choice,
            json!({"type":"string","enum":["queued","steer","recorded"]}),
        ),
        Kind::State => (
            Editor::Choice,
            json!({"type":"string","enum":["pending","working","waiting_for_children","waiting_for_parent","result_available","completed","cancelled","failed"]}),
        ),
        Kind::Outcome => (
            Editor::Choice,
            json!({"type":"string","enum":["succeeded","failed","cancelled"]}),
        ),
    };
    Field {
        label,
        source,
        editor,
        required: matches!(kind, Kind::Outcome),
        schema,
        sensitive: matches!(kind, Kind::Private),
    }
}

pub(super) static CONTEXT: LazyLock<Fields> = LazyLock::new(|| {
    [
        ("cwd", "当前目录", Kind::Path),
        ("role", "发起角色", Kind::Role),
        ("thread_id", "来源会话", Kind::Session),
        ("task_id", "来源任务", Kind::Task),
        ("run_id", "来源执行", Kind::Identifier),
        ("call_id", "工具调用", Kind::Identifier),
        ("parent_call_id", "上层调用", Kind::Identifier),
    ]
    .into_iter()
    .map(|(id, label, kind)| (id.into(), output(label.into(), Source::Context, kind)))
    .collect()
});

pub(super) static OUTCOME: LazyLock<Fields> = LazyLock::new(|| {
    Fields::from([
        (
            "status".into(),
            output("执行结果".into(), Source::Outcome, Kind::Outcome),
        ),
        (
            "error".into(),
            output("失败或拒绝详情".into(), Source::Outcome, Kind::Private),
        ),
    ])
});

fn schemas() -> Result<BTreeMap<String, (Provider, Value)>> {
    let native: Vec<Value> = serde_json::from_str(include_str!("native.json"))?;
    let mut schemas = BTreeMap::new();
    for t in native {
        let name = crate::string(&t, "name")?;
        ensure!(
            crate::pi::NATIVE_TOOLS.contains(&name) && name != "codemode",
            "Unknown native schema {name}"
        );
        ensure!(
            schemas
                .insert(name.into(), (Provider::Pi, t["parameters"].clone()))
                .is_none(),
            "Duplicate native schema {name}"
        );
    }
    // Only the frozen workflow can supply the role choices. Keep the editor
    // typed without retaining any role IDs from a project or chat session.
    let mut delegate = crate::orchestration::delegation::tool(&json!({
        "agent_workflow":true,
        "delegation_role_schema":{"type":"string","enum":["placeholder"]}
    }))
    .context("Missing delegation schema")?;
    delegate["parameters"]["properties"]["role"]
        .as_object_mut()
        .context("Missing role schema")?
        .remove("enum");
    let mut workflow = super::super::tools::extra_schemas();
    workflow.extend([super::super::tools::plan_schema(), delegate]);
    for t in workflow {
        let name = crate::string(&t, "name")?;
        ensure!(
            schemas
                .insert(name.into(), (Provider::Orbita, t["parameters"].clone()))
                .is_none(),
            "Conflicting schema {name}"
        );
    }
    let notification = local_notification();
    ensure!(
        schemas
            .insert(
                notification.id.into(),
                (
                    Provider::Orbita,
                    json!({
                        "type":"object", "additionalProperties":false, "required":["recipient"],
                        "properties":{"recipient":notification.target}
                    })
                )
            )
            .is_none(),
        "Notification adapter conflicts with a Pi tool"
    );
    Ok(schemas)
}

fn compatible(editor: Editor, schema: &Value) -> bool {
    let ty = &schema["type"];
    match editor {
        Editor::Number => ty == "integer" || ty == "number",
        Editor::Toggle => ty == "boolean",
        Editor::List => ty == "array",
        Editor::Choice => ty == "string" && schema["enum"].is_array(),
        Editor::Identifier => {
            ty == "integer" || ty == "string" || ty == &json!(["integer", "string"])
        }
        Editor::ReadOnly => false,
        _ => ty == "string" && schema.get("enum").is_none(),
    }
}

pub(super) fn parse(text: &str) -> Result<Catalog> {
    let mut options = serde_saphyr::Options::default();
    options.merge_keys = serde_saphyr::MergeKeyPolicy::Error;
    options.reject_unsupported_tags = true;
    let entries: Vec<Entry> = serde_saphyr::from_str_with_options(text, options)?;
    let mut registered = schemas()?;
    let mut catalog = Catalog::new();
    for entry in entries {
        let Entry {
            id,
            source,
            label,
            description,
            effect,
            triggers,
            action,
            inputs: declarations,
            receipts: outputs,
        } = entry;
        let (provider, parameters) = registered
            .remove(&id)
            .with_context(|| format!("Unknown or duplicate tool {id}"))?;
        ensure!(
            provider == source && !label.trim().is_empty() && !description.trim().is_empty(),
            "Invalid metadata for {id}"
        );
        ensure!(
            triggers.len() <= 2 && (triggers.len() != 2 || triggers[0] != triggers[1]),
            "Duplicate stage for {id}"
        );
        ensure!(
            match action {
                None => true,
                Some(Action::ThreadSend) =>
                    id == "thread_send"
                        && source == Provider::Orbita
                        && effect == Effect::MailboxWrite,
                Some(Action::NotifyLocal) =>
                    id == local_notification().id
                        && source == Provider::Orbita
                        && effect == Effect::LocalNotification,
            } && (id != local_notification().id || triggers.is_empty()),
            "No action adapter for {id}"
        );
        let properties = parameters["properties"]
            .as_object()
            .context("Missing schema properties")?;
        let mut inputs = Fields::new();
        for (key, label, editor) in declarations {
            let schema = properties
                .get(&key)
                .with_context(|| format!("Unknown input {id}.{key}"))?
                .clone();
            ensure!(
                !label.trim().is_empty() && compatible(editor, &schema),
                "Invalid editor for {id}.{key}"
            );
            let required = crate::array_items(&parameters["required"]).any(|s| s == &key);
            // Only known scalar inputs can leave the event. YAML cannot expose command,
            // message, title, file contents, questions, search terms, or locator payloads.
            let sensitive = !matches!(
                key.as_str(),
                "recipient"
                    | "path"
                    | "offset"
                    | "limit"
                    | "timeout"
                    | "ignoreCase"
                    | "literal"
                    | "context"
                    | "role"
                    | "mode"
                    | "task_id"
                    | "thread_id"
                    | "view"
                    | "message_id"
                    | "version"
                    | "to"
                    | "reply_to"
            );
            let field = Field {
                label,
                source: Source::Input,
                editor,
                required,
                schema,
                sensitive,
            };
            ensure!(
                inputs.insert(key, field).is_none(),
                "Duplicate input for {id}"
            );
        }
        ensure!(
            inputs.len() == properties.len(),
            "Incomplete input coverage for {id}"
        );
        let mut receipts = Fields::new();
        for (key, label, kind) in outputs {
            ensure!(
                !label.trim().is_empty()
                    && permitted(&id, &key, kind)
                    && !key.is_empty()
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "Invalid receipt for {id}.{key}"
            );
            ensure!(
                receipts
                    .insert(key, output(label, Source::Receipt, kind))
                    .is_none(),
                "Duplicate receipt for {id}"
            );
        }
        catalog.insert(
            id.clone(),
            Tool {
                id,
                source,
                label,
                description,
                effect,
                triggers,
                action,
                parameters,
                inputs,
                receipts,
            },
        );
    }
    ensure!(
        registered.is_empty(),
        "Missing semantics for {:?}",
        registered.keys()
    );
    Ok(catalog)
}
