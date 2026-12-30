//! Delegation targets come from the frozen workflow role pool.
use crate::store::Task;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

mod receipt;
pub(crate) use receipt::{Reservations, bind_delegation};

impl crate::store::Task {
    pub(crate) fn research_phase(&self) -> bool {
        (self.brainstorming_delivery() && self.phase == "brainstorm_plan")
            || (self.can_delegate() && self.data["research_frame"].is_object())
    }
}

/// Expose routing metadata only. Prompts and model selection belong to the selected agent.
pub(crate) fn configure_workflow(task: &Task, context: &mut Value) -> Result<()> {
    let definition = configure_pool(task, context)?;
    let caller = if context["assignment"].is_object() || task.parent_id.is_some() {
        context["workflow_role"].as_str()
    } else {
        definition["entry"].as_str()
    };
    let caller = caller.map(str::to_owned);
    apply_wait_policy(definition, caller.as_deref(), context)
}

/// A publisher is a host job with no workflow caller. Incoming assignment
/// validation uses the full pool before applying the recipient's wait rules.
pub(crate) fn configure_pool<'a>(task: &'a Task, context: &mut Value) -> Result<&'a Value> {
    let definition = crate::workflow::task_definition(task)?;
    if let Some(fields) = context.as_object_mut() {
        fields.remove("delegation_wait_for");
        fields.remove("disabled_self_call");
    }
    let roles = definition["roles"]
        .as_object()
        .context("Missing workflow roles.")?;
    let mut guidance = String::from(
        "Match the task to role descriptions in orchestrator_capabilities. Use preferred as a tie-breaker and check wait_required. Omit role for a general assistant.",
    );
    let selections: serde_json::Map<_, _> = roles
        .iter()
        .filter_map(|(id, role)| {
            let tools = role["tools"].as_object()?;
            Some((id.clone(), json!(tools.keys().collect::<Vec<_>>())))
        })
        .collect();
    if !selections.is_empty() {
        guidance.push_str(&format!(
            " Explicit optional tool selections by role (phase restrictions still apply): {}.",
            Value::Object(selections)
        ));
    }
    // Only roles with a declared check use the development candidate pipeline.
    let (implementations, researchers): (Vec<_>, Vec<_>) = roles
        .keys()
        .partition(|id| crate::workflow::runs_checks(&roles[*id]));
    if task.mode.is_development() {
        guidance.push_str(&format!(
            " Implementation roles: {}. Other targets do research.",
            json!(implementations)
        ));
    }
    context["agent_workflow"] = json!(true);
    context["delegation_role_schema"] = json!({
        "type":"string", "enum":roles.keys().collect::<Vec<_>>(),
        "description":guidance
    });
    context["native_search_roles"] = json!(
        roles
            .iter()
            .filter_map(|(id, role)| crate::workflow::roles::uses_native_search(role).then_some(id))
            .collect::<Vec<_>>()
    );
    context["research_roles"] = json!(researchers);
    if task.mode.is_development() && !context["assignment"].is_object() {
        // The planner reopens the checked integration candidate for synthesis
        // only. Rebinding its frozen role must not reopen the split operation.
        context["can_delegate"] =
            json!(task.can_delegate() && !context["integration_candidate"].is_string());
    }
    if context["assignment"].is_object() {
        validate_workflow_assignment(context, &context["assignment"])?;
        context["workflow_role"] = context["assignment"]
            .get("workflow_role")
            .unwrap_or(&context["assignment"]["role"])
            .clone();
    } else if task.parent_id.is_some() {
        if let Some(role) = task.data.get("workflow_role") {
            ensure!(
                role.is_null() || role.as_str().is_some_and(|id| roles.contains_key(id)),
                "Unknown workflow role {role}."
            );
            context["workflow_role"] = role.clone();
        }
        if let Some(references) = task.data.get("references") {
            validate_references(context, &context["workflow_role"], references)?;
            context["references"] = references.clone();
        }
    }
    Ok(definition)
}

pub(crate) fn apply_wait_policy(
    definition: &Value,
    caller: Option<&str>,
    context: &mut Value,
) -> Result<()> {
    if let Some(id) = caller {
        let role = definition["roles"]
            .get(id)
            .context("Unknown delegation caller.")?;
        if role["self_call_limit"].as_u64().unwrap_or(0) == 0 {
            context["disabled_self_call"] = json!(id);
        }
        if let Some(ids) = role
            .get("wait_for")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        {
            context["delegation_wait_for"] = ids.clone();
        }
    }
    Ok(())
}

const TITLE_MAX: usize = 80;

fn requested_title(args: &Value) -> Result<Option<&str>> {
    let Some(value) = args.get("title") else {
        return Ok(None);
    };
    let title = super::research::body(value, "title")?;
    ensure!(
        title.chars().count() <= TITLE_MAX
            && !title
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "delegate_task.title must be one line of at most {TITLE_MAX} characters."
    );
    Ok(Some(title.trim()))
}

// Shared transactional admission for root assignments, nested research, and
// direct development splits. Recheck before any early return for absent locators.
// Only qualify bare message IDs. A locator never grants permission to read
// the referenced thread, and must not copy any of its content.
pub(crate) fn qualify_messages(
    db: &crate::store::Db<'_>,
    task: &Task,
    caller: Option<&super::model::WorkNode>,
    job: &mut Value,
) -> Result<()> {
    if let Some(target) = job["role"].as_str().filter(|id| !id.is_empty()) {
        crate::workflow::roles::check_self_call(db, task, caller, target)?;
    }
    let Some(items) = job.get_mut("references").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut bare = items
        .iter_mut()
        .filter(|item| {
            item.as_object().is_some_and(|fields| {
                fields.contains_key("message_id")
                    && fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "message_id" | "version"))
            })
        })
        .peekable();
    if bare.peek().is_none() {
        return Ok(());
    }
    let session = match caller {
        Some(node) => crate::workflow::threads::sessions::latest(db, task, Some(node))?,
        None => crate::workflow::threads::task_session(db, task)?,
    }
    .filter(|id| !id.trim().is_empty())
    .context("A local message reference requires the caller's recorded Pi session.")?;
    for item in bare {
        item["thread_id"] = json!(session);
    }
    Ok(())
}

const LOCATORS: &[&str] = &[
    "thread_id",
    "message_id",
    "task_id",
    "record_id",
    "submission_id",
    "path",
    "file",
    "version",
];

fn validate_references(context: &Value, role: &Value, references: &Value) -> Result<()> {
    let references = references
        .as_array()
        .context("references must be an array of locators.")?;
    ensure!(
        references.is_empty()
            || !crate::array_items(&context["native_search_roles"]).any(|id| id == role),
        "Native search cannot use references. Supply a standalone public question."
    );
    for reference in references {
        let fields = reference
            .as_object()
            .context("Expected a reference locator.")?;
        ensure!(
            fields.keys().any(|key| key != "version")
                && fields.iter().all(|(key, value)| {
                    LOCATORS.contains(&key.as_str())
                        && (value
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0'))
                            || (matches!(key.as_str(), "message_id" | "version") && value.is_u64()))
                }),
            "References must identify a message, task, record or file without inline content."
        );
    }
    Ok(())
}

/// Used when accepting a parsed delegation and again when restoring its durable record.
pub(crate) fn validate_workflow_assignment(context: &Value, job: &Value) -> Result<()> {
    if let Some(delegation) = job.get("delegation") {
        receipt::validate(delegation)?;
        receipt::effective_mode(context, &job["role"], delegation.get("mode"))?;
    }
    validate_assignment_fields(context, job)
}

pub(super) fn validate_assignment_fields(context: &Value, job: &Value) -> Result<()> {
    ensure!(
        job.get("pass_context").is_none() && job.get("context").is_none(),
        "Workflow delegations use a fresh session. Supply references for material to read."
    );
    let role = &job["role"];
    if job.get("workflow_role").is_some_and(Value::is_null) {
        ensure!(role.is_null() || role == "", "Conflicting workflow role.");
    } else if job.get("role").is_some() || job.get("workflow_role").is_some() {
        ensure!(
            role.is_string()
                && job.get("workflow_role").is_none_or(|id| id == role)
                && crate::array_items(&context["delegation_role_schema"]["enum"])
                    .any(|id| id == role),
            "Unknown workflow role {role}. Choose a declared role from orchestrator_capabilities."
        );
    }
    if let Some(references) = job.get("references") {
        validate_references(context, role, references)?;
    }
    Ok(())
}

#[test]
fn caller_wait_policy_applies_only_to_outgoing_delegations() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let snapshot = crate::workflow::template::parse(&json!({
        "name":"Policy", "entry":"lead", "roles":{
            "lead":{"prompt":"Work","delegates":["lead"],"wait_for":["peer"],"hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
            "peer":{"prompt":"Review","tools":{"read":"Private guidance"}}
        }
    }).to_string())?;
    let task = store.write(|db| {
        db.add_local(
            &crate::settings::spec_from_text("Check policy")?,
            json!({"agent_workflow":snapshot}),
        )
    })?;
    let mut context = json!({"delegation_wait_for":["lead"]});
    configure_workflow(&task, &mut context)?;
    let tool = tool(&context).unwrap();
    let guidance = tool["parameters"]["properties"]["role"]["description"]
        .as_str()
        .unwrap();
    assert!(guidance.contains(r#""peer":["read"]"#));
    assert!(!guidance.contains("Private guidance"));
    assert!(
        tool["parameters"]["properties"]["mode"]["description"]
            .as_str()
            .unwrap()
            .contains("peer")
    );
    let mut reservations = Reservations::default();
    let mut call =
        json!({"name":"delegate_task","call_id":"1","args":{"task":"Review","role":"peer"}});
    call["args"]["title"] = json!("Check claim");
    call["args"]["mode"] = json!("async");
    let error = reservations
        .stage("token", &call, &context, false, false)
        .unwrap_err();
    assert!(error.to_string().contains("mode=\"wait\""));
    call["args"].as_object_mut().unwrap().remove("mode");
    for nested in [false, true] {
        let mut reservations = Reservations::default();
        let receipt = reservations.stage("token", &call, &context, false, nested)?;
        assert_eq!(receipt["should_yield"], true);
        assert_eq!(receipt["mode"], "wait");
        assert_eq!(receipt["recorded"], false);
        assert!(reservations.finish().is_err());
        let mut action = json!({"name":"delegate_task","args":call["args"]});
        action["delegation"] =
            json!({"mode":"wait","thread_id":receipt["thread_id"],"task_id":receipt["task_id"]});
        let event = json!({"toolCallId":"1","isError":false,
            "result":{"details":{"operation":action,"dispatch":true}}});
        reservations.accept(&event)?;
        reservations.finish()?;
        assert!(reservations.accept(&event).is_err());
        let mut job = research_job(&context, "peer", &call["args"], 0)?;
        bind_delegation(&context, &action, &mut job)?;
        assert_eq!(job["title"], "Check claim");
        action["delegation"]["mode"] = json!("async");
        assert!(bind_delegation(&context, &action, &mut job).is_err());
    }
    call["args"]["mode"] = json!("wait");
    let receipt = reservations.stage("token", &call, &context, false, false)?;
    assert_eq!(receipt["should_yield"], true);
    let job = research_job(&context, "peer", &call["args"], 0)?;
    assert!(
        parse(&context, &json!({"task":"Work","role":"lead"}))
            .unwrap_err()
            .to_string()
            .contains("self_call_limit")
    );
    parse(&context, &json!({"task":"Work"}))?;
    context["assignment"] = job;
    configure_workflow(&task, &mut context)?;
    assert!(context.get("delegation_wait_for").is_none());
    parse(
        &context,
        &json!({"task":"Work","role":"lead","mode":"async"}),
    )?;
    Ok(())
}

fn workflow_tool(schema: Value) -> Value {
    let fields = LOCATORS
        .iter()
        .map(|&key| {
            let field = match key {
                "message_id" | "version" => json!({"type":["string","integer"]}),
                _ => json!({"type":"string","minLength":1}),
            };
            (key.to_owned(), field)
        })
        .collect::<serde_json::Map<_, _>>();
    json!({"name":"delegate_task", "description":"Delegate a self-contained task to a fresh session. Check thread_list by role for existing work. Use thread_read (view=result) to reuse findings, thread_send to redirect active work, or follow_up when available for a recheck. For a new review, state what changed. Send research separately from implementation.",
    "parameters":{"type":"object","required":["task"],"additionalProperties":false,"properties":{
        "title":{"type":"string","minLength":1,"maxLength":TITLE_MAX,
            "pattern":r"^[^\x00-\x1f\x7f-\x9f\u2028\u2029]*[^\s\x00-\x1f\x7f-\x9f][^\x00-\x1f\x7f-\x9f\u2028\u2029]*$",
            "description":"Short single-line display title. Keep the full instructions in task."},
        "task":{"type":"string","minLength":1}, "role":schema,
        "mode":{"type":"string","enum":["async","wait"],"description":"Default async lets you continue independent work before ending this turn. Use wait to yield the slot after the batch. IDs are staged until clean settlement and scheduler validation. Collect results on resume."},
        "references":{"type":"array","description":"Optional locators only. For a message in this session supply message_id, optionally with version. Include thread_id for another session. Reads require separate authorization. Omit for native search.","items":{"type":"object","minProperties":1,"properties":fields,"additionalProperties":false}}
    }}})
}

pub(crate) fn is_research(context: &Value, role: &str) -> bool {
    role.is_empty()
        || context["research_roles"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == role))
}

pub(crate) fn follow_up(context: &Value) -> Option<Value> {
    let targets = context["available_analysts"]
        .as_array()
        .filter(|a| !a.is_empty())?;
    Some(
        json!({"name":"follow_up","description":"Ask an existing researcher to clarify or recheck a point. Call alone, then summarize and wait for the report.","parameters":{
            "type":"object","properties":{"target":{"type":"string","enum":targets},"question":{"type":"string","minLength":1}},
            "required":["target","question"],"additionalProperties":false
        }}),
    )
}

pub(crate) fn tool(context: &Value) -> Option<Value> {
    let schema = &context["delegation_role_schema"];
    if context["agent_workflow"] != true || schema["enum"].as_array()?.is_empty() {
        return None;
    }
    let mut tool = workflow_tool(schema.clone());
    if let Some(id) = context["disabled_self_call"].as_str() {
        tool["description"] = json!(format!(
            "{} You cannot delegate to your own role ({id}).",
            tool["description"].as_str().unwrap()
        ));
    }
    if let Some(ids) = context.get("delegation_wait_for") {
        let description = &mut tool["parameters"]["properties"]["mode"]["description"];
        *description = json!(format!(
            "For roles {ids}, the host automatically waits. Omit mode. Otherwise: {}",
            description.as_str().unwrap_or_default()
        ));
    }
    Some(tool)
}

pub(crate) fn parse(context: &Value, args: &Value) -> Result<String> {
    ensure!(
        context["agent_workflow"] == true && context["delegation_role_schema"]["enum"].is_array(),
        "Missing frozen delegation roles."
    );
    ensure!(
        args.as_object()
            .is_some_and(|fields| fields.keys().all(|key| matches!(
                key.as_str(),
                "task" | "title" | "role" | "references" | "mode"
            ))),
        "Unexpected workflow delegation field."
    );
    requested_title(args)?;
    receipt::effective_mode(context, &args["role"], args.get("mode"))?;
    super::research::body(&args["task"], "task")?;
    validate_workflow_assignment(context, args)?;
    let exhausted = &context["exhausted_self_call"];
    if exhausted["node"].is_string() && exhausted["node"] == context["orch_node_id"] {
        ensure!(
            args["role"] != exhausted["role"],
            "Role {} reached self_call_limit={}. Choose a different role.",
            exhausted["role"],
            exhausted["limit"]
        );
    }
    if let Some(id) = context["disabled_self_call"].as_str() {
        ensure!(
            args["role"] != id,
            "Role {id:?} has self_call_limit=0. Choose a different role."
        );
    }
    // The unbound assistant stores workflow_role: null alongside an empty display ID.
    Ok(args["role"].as_str().unwrap_or_default().to_owned())
}

pub(crate) fn target_role<'a>(context: &'a Value, target: &Value) -> Option<&'a str> {
    let crate::interaction::Node::Analyst(i) = crate::interaction::Node::parse(target.as_str()?)?
    else {
        return None;
    };
    context["untrusted_framing"]["analysts"][i]["role"].as_str()
}

pub(crate) fn research_job(
    context: &Value,
    role: &str,
    args: &Value,
    index: usize,
) -> Result<Value> {
    let title = requested_title(args)?
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Researcher {}", index + 1));
    let mut job =
        json!({"role":role,"workflow_role":args["role"],"title":title,"detail":args["task"]});
    if let Some(references) = args.get("references") {
        job["references"] = references.clone();
    }
    validate_workflow_assignment(context, &job)?;
    Ok(job)
}
