//! Reservations live only for one Pi request. They cannot start work or
//! unblock a parent. The scheduler consumes them only after clean settlement.
use super::*;
use crate::orchestration::records::canonical_digest;
use std::collections::HashMap;

// Raw arguments can omit mode. Scheduler receipts must carry the effective
// mode and still satisfy the frozen caller's policy at admission.
pub(super) fn effective_mode(
    context: &Value,
    role: &Value,
    mode: Option<&Value>,
) -> Result<&'static str> {
    let required = crate::array_items(&context["delegation_wait_for"]).any(|id| id == role);
    match mode {
        None => Ok(if required { "wait" } else { "async" }),
        Some(value) if value == "wait" => Ok("wait"),
        Some(value) if value == "async" && !required => Ok("async"),
        Some(value) if value == "async" => {
            anyhow::bail!("Delegating to {role} requires mode=\"wait\". Omit mode or use wait.")
        }
        Some(_) => anyhow::bail!("delegate_task.mode must be async or wait."),
    }
}

pub(super) fn validate(receipt: &Value) -> Result<()> {
    let task = crate::string(receipt, "task_id")?;
    let thread = crate::string(receipt, "thread_id")?;
    let node = |id: &str| id.strip_prefix("n_").is_some_and(crate::valid_id);
    ensure!(
        receipt.as_object().is_some_and(|fields| fields.len() == 3)
            && ((node(task) && thread == task)
                || (crate::valid_id(task)
                    && (thread == task || thread.strip_prefix("n_") == Some(task))))
            && receipt.get("mode").is_some(),
        "Malformed workflow delegation receipt."
    );
    Ok(())
}

#[derive(Default)]
pub(crate) struct Reservations {
    calls: HashMap<String, Value>,
    // Keep the original locator even after Pi echoes the operation in accept().
    work: HashMap<String, Value>,
}

impl Reservations {
    pub(crate) fn stage(
        &mut self,
        token: &str,
        call: &Value,
        context: &Value,
        development: bool,
        nested: bool,
    ) -> Result<Value> {
        ensure!(
            context["agent_workflow"] == true && call["name"] == "delegate_task",
            "Expected an explicit workflow delegation."
        );
        let id = crate::nonempty_text(&call["call_id"]).context("Missing delegation call ID.")?;
        ensure!(
            !self.calls.contains_key(id),
            "Duplicate delegation call ID."
        );
        let args = &call["args"];
        let role = super::parse(context, args)?;
        let implementation = development && !super::is_research(context, &role);
        let mode = effective_mode(context, &args["role"], args.get("mode"))?;
        // Titles and wait preferences change presentation and scheduling only.
        // Preserve task text exactly, including whitespace in code samples.
        let references = args["references"].as_array().map_or(&[][..], Vec::as_slice);
        let work = canonical_digest(&json!([role, args["task"], references]));
        if let Some(first) = self.work.get(&work) {
            anyhow::bail!(
                "Already staged in this request: {first}. No new assignment. Finish the batch and check task_status after settlement. Send a distinct task or changed evidence for another review."
            );
        }
        // A nested implementation has both a research mailbox and a real
        // development task. Other assignments use one ID for both lookups.
        let digest = canonical_digest(&json!(["workflow-delegation", token, id]));
        let key = &digest[..32];
        let node = format!("n_{key}");
        let task = if implementation { key } else { &node };
        let thread = if nested { &node } else { task };
        let receipt = json!({"mode":mode,"task_id":task,"thread_id":thread});
        self.work.insert(work, receipt.clone());
        self.calls.insert(
            id.to_owned(),
            json!({"name":"delegate_task","args":args,"delegation":receipt}),
        );
        Ok(crate::patch(
            &receipt,
            json!({"status":"staged","recorded":false,"should_yield":mode == "wait"}),
        ))
    }

    pub(crate) fn accept(&mut self, event: &Value) -> Result<()> {
        let id = crate::string(event, "toolCallId")?;
        let expected = self.calls.remove(id);
        let details = &event["result"]["details"];
        if event["isError"] == true && expected.is_none() {
            return Ok(());
        }
        ensure!(
            expected.is_some()
                && expected.as_ref() == details.get("operation")
                && details["dispatch"] == true
                && event["isError"] == false,
            "Unconfirmed workflow delegation."
        );
        Ok(())
    }

    pub(crate) fn finish(&self) -> Result<()> {
        ensure!(self.calls.is_empty(), "Missing staged delegation receipt.");
        Ok(())
    }
}

// Preflight parses public arguments before there is any reservation. Only
// settled operations have a sibling receipt supplied by the host.
pub(crate) fn bind_delegation(context: &Value, action: &Value, job: &mut Value) -> Result<()> {
    if context["agent_workflow"] != true {
        return Ok(());
    }
    if let Some(title) = requested_title(&action["args"])? {
        job["title"] = json!(title);
    }
    if let Some(receipt) = action.get("delegation") {
        validate(receipt)?;
        ensure!(
            receipt["mode"]
                == effective_mode(context, &action["args"]["role"], action["args"].get("mode"))?,
            "Mismatched delegation mode."
        );
        job["delegation"] = receipt.clone();
    }
    Ok(())
}

#[test]
fn repeated_work_reuses_the_first_reservation_until_settlement() -> Result<()> {
    let context = json!({"agent_workflow":true,"delegation_role_schema":{"enum":["dev","peer"]}});
    let mut batch = Reservations::default();
    let mut call = json!({"name":"delegate_task","call_id":"a","args":{
        "role":"dev","task":"Check parser","references":[{"path":"parser.rs","version":1}]
    }});
    let first = batch.stage("token", &call, &context, true, true)?;
    let event = json!({"toolCallId":"a","isError":false,"result":{"details":{
        "dispatch":true,"operation":{"name":"delegate_task","args":call["args"],
        "delegation":{"mode":"async","task_id":first["task_id"],"thread_id":first["thread_id"]}}
    }}});
    call["args"]["title"] = json!("Second title");
    call["args"]["mode"] = json!("wait");
    for id in ["b", "c"] {
        if id == "c" {
            batch.accept(&event)?;
        }
        call["call_id"] = json!(id);
        let error = batch
            .stage("token", &call, &context, true, true)
            .unwrap_err();
        let message = crate::redact(&error.to_string());
        for field in ["task_id", "thread_id"] {
            assert!(message.contains(first[field].as_str().unwrap()));
        }
        batch.accept(&json!({"toolCallId":id,"isError":true}))?;
    }
    batch.finish()?;
    call["call_id"] = json!("d");
    call["args"]["role"] = json!("peer");
    batch.stage("token", &call, &context, true, true)?;
    call["call_id"] = json!("e");
    call["args"]["role"] = json!("dev");
    call["args"]["references"][0]["version"] = json!(2);
    batch.stage("token", &call, &context, true, true)?;
    call["call_id"] = json!("f");
    call["args"].as_object_mut().unwrap().remove("references");
    batch.stage("token", &call, &context, true, true)?;
    call["call_id"] = json!("g");
    call["args"]["references"] = json!([]);
    assert!(batch.stage("token", &call, &context, true, true).is_err());
    Ok(())
}
