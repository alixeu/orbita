//! Only operations with a workflow effect are exposed to Pi. Markdown is never
//! parsed for a decision, a citation or a change in permissions.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{review, submissions};
use crate::orchestration::{delegation, mailbox, tools::tool};

use crate::string;

/// Extension tools for one phase. Generic evidence and orchestration tools are
/// added by the session builder; native tools follow the access pattern.
pub(crate) fn tools(phase: &str, _delivery: bool, context: &Value) -> Vec<Value> {
    let text = json!({"type":"string","minLength":1});
    let mut ops = Vec::new();
    match phase {
        "brainstorm_verify" => {
            let paths: Vec<Value> = crate::array_items(&context["untrusted_candidate_documents"])
                .filter_map(|doc| doc.get("path").cloned())
                .collect();
            if context["allowed_record_ids"].is_array() {
                ops.push(submissions::read_submission_schema());
            }
            ops.push(review::check_document_schema(&paths));
            ops.push(review::request_changes_schema());
            ops.push(review::approve_review_schema());
            ops.push(mailbox::adjudicate_dispute_schema());
        }
        "brainstorm_overall" | "brainstorm_synthesize" => {
            ops.extend(delegation::tool(context));
            if phase == "brainstorm_synthesize" {
                ops.extend(delegation::follow_up(context));
            }
            if phase == "brainstorm_synthesize" || context["untrusted_earlier_research"].is_array()
            {
                ops.push(submissions::read_submission_schema());
            }
            if phase == "brainstorm_synthesize" {
                ops.push(mailbox::adjudicate_dispute_schema());
            }
            ops.push(tool(
                "add_acceptance",
                "Register a verifiable requirement for the current deliverable. State the observable result and how to check it.",
                json!({"text":text}),
                &["text"],
            ));
            ops.push(tool(
                "request_review",
                "Submit finished worktree files for independent review. Keep delegation and submission in separate turns.",
                json!({
                    "proposal_summary":{"type":"string","minLength":1,"description":"Overall proposal summary. Falls back to your reply if omitted."},
                    "revision_notes":{"type":"string","minLength":1,"description":"For each returned finding, give the fix or evidence and its effect on the conclusion."},
                    "paths":{"type":"array","minItems":1,"uniqueItems":true,"items":text,"description":"Optional repository-relative deliverable paths written with native tools."}
                }),
                &[],
            ));
        }
        "research_supervise" if !super::is_consult(context) => {
            ops.push(tool("accept_contribution",
                "Confirm the researcher's submission is usable. Briefly summarize the adopted findings and their applicability conditions in your reply.",
                json!({"adopted":{"type":"string","minLength":1,"description":"Conclusions usable downstream and their applicability conditions."}}),
                &["adopted"]));
            ops.push(tool("guide_researcher",
                "Return the submission for more research. instruction states the missing evidence, why it changes the conclusion, and how to verify it.",
                json!({"instruction":{"type":"string","minLength":1}}),
                &["instruction"]));
        }
        "research_analyze" if crate::orchestration::access::can_read_submission(context) => {
            if context["can_delegate"] != false
                && context["scheduler_purpose"] == "research.assigned"
            {
                ops.extend(delegation::tool(context));
            }
            ops.push(submissions::amend_submission_schema());
            ops.push(submissions::read_submission_schema());
        }
        _ => {}
    }
    ops
}

type Call<'a> = (&'a str, &'a Value);

fn validated_calls<'a>(
    phase: &str,
    delivery: bool,
    context: &Value,
    actions: &'a [Value],
) -> Result<Vec<Call<'a>>> {
    let ops = tools(phase, delivery, context);
    let mut calls = Vec::new();
    for action in actions {
        let name = string(action, "name")?;
        let op = ops
            .iter()
            .find(|op| op["name"] == name)
            .with_context(|| format!("Unexpected {name} in {phase}."))?;
        let args = &action["args"];
        let params = &op["parameters"];
        ensure!(
            args.as_object().is_some_and(|fields| fields
                .keys()
                .all(|key| params["properties"].get(key).is_some())
                && crate::array_items(&params["required"])
                    .all(|key| fields.contains_key(key.as_str().unwrap_or_default()))),
            "Invalid {name} arguments."
        );
        calls.push((name, args));
    }
    Ok(calls)
}

/// A dispatch submitted during drafting keeps the current draft and resumes
/// synthesis after the new researchers finish.
pub(crate) fn dispatch_plan(phase: &str, context: &Value, actions: &[Value]) -> Result<Value> {
    let calls = validated_calls(phase, true, context, actions)?;
    frame("Dispatch research assignments.", &calls, context, actions)
}

fn frame(text: &str, calls: &[Call<'_>], context: &Value, actions: &[Value]) -> Result<Value> {
    let mut analysts = Vec::new();
    for (index, (name, args)) in calls.iter().enumerate() {
        ensure!(
            *name == "delegate_task",
            "Cannot combine research assignments with {name}."
        );
        let role = delegation::parse(context, args)?;
        let mut job = crate::orchestration::delegation::research_job(context, &role, args, index)?;
        crate::orchestration::delegation::bind_delegation(context, &actions[index], &mut job)?;
        analysts.push(job);
    }
    ensure!(
        !analysts.is_empty(),
        "A research plan needs at least one assignment."
    );
    let mut seen = std::collections::HashSet::new();
    for job in &analysts {
        ensure!(
            seen.insert(crate::orchestration::research::assignment_key(job)),
            "Duplicate question in this batch. Choose a different role, brief or reference."
        );
    }
    Ok(json!({"status":"frame","summary":text,"analysts":analysts}))
}

pub(crate) fn complete(
    phase: &str,
    delivery: bool,
    context: &Value,
    text: &str,
    actions: &[Value],
) -> Result<Value> {
    ensure!(
        !text.trim().is_empty() && !text.contains('\0'),
        "Missing final reply."
    );
    // Only the host can construct document records, after authenticating Pi's disk receipts.
    let (documents, operations): (Vec<_>, Vec<_>) = actions
        .iter()
        .cloned()
        .partition(|a| a["name"] == "document");
    ensure!(
        documents.is_empty() || matches!(phase, "brainstorm_overall" | "brainstorm_synthesize"),
        "Unexpected draft files."
    );
    let mut calls = validated_calls(phase, delivery, context, &operations)?;
    calls.extend(documents.iter().map(|a| ("document", &a["args"])));
    if let [("follow_up", args)] = calls.as_slice() {
        return Ok(crate::patch(args, json!({"status":"probe","summary":text})));
    }
    match phase {
        "brainstorm_verify" => review(text, &calls, context),
        "brainstorm_overall" | "brainstorm_synthesize"
            if calls.iter().any(|(name, _)| *name == "delegate_task") =>
        {
            frame(text, &calls, context, &operations)
        }
        "brainstorm_overall" | "brainstorm_synthesize" => draft(text, &calls),
        "research_supervise" => supervise(context, text, &calls),
        _ => bail!("Unknown brainstorming phase {phase}."),
    }
}

fn draft(text: &str, calls: &[Call<'_>]) -> Result<Value> {
    let mut result = json!({"status":"draft","summary":text});
    let mut docs = Vec::new();
    for &(name, args) in calls {
        match name {
            "document" => docs.push(args.clone()),
            "add_acceptance" => append(
                &mut result,
                "implementation_acceptance",
                args["text"].clone(),
            ),
            "request_review" => {
                result["review_required"] = json!(true);
                if let Some(summary) = crate::nonempty_text(&args["proposal_summary"]) {
                    result["summary"] = json!(summary);
                }
                if let Some(notes) = crate::nonempty_text(&args["revision_notes"]) {
                    result["revision_notes"] = json!(notes);
                }
            }
            _ => bail!("Unexpected {name} while drafting."),
        }
    }
    ensure!(
        calls.iter().any(|(name, _)| *name == "request_review"),
        "Finish with request_review after writing the candidate files."
    );
    result["documents"] = Value::Array(docs);
    Ok(result)
}

fn review(text: &str, calls: &[Call<'_>], context: &Value) -> Result<Value> {
    let files = context["untrusted_candidate_documents"]
        .as_array()
        .context("Missing candidate documents.")?;
    let decision = calls
        .iter()
        .filter(|(name, _)| matches!(*name, "approve_review" | "request_changes"))
        .collect::<Vec<_>>();
    ensure!(
        decision.len() == 1,
        "Choose one review decision: approve_review or request_changes."
    );
    let (name, args) = decision[0];
    let approving = *name == "approve_review";
    let mut result = json!({"summary":text});
    let checks: Vec<_> = calls
        .iter()
        .filter(|(name, args)| {
            *name == "check_document" && files.iter().any(|doc| review::valid_check(doc, args))
        })
        .map(|(_, args)| (*args).clone())
        .collect();
    if approving {
        for doc in files {
            ensure!(
                checks.iter().any(|args| args["path"] == doc["path"]),
                "Use an exact quotation from the candidate document {} and an assessment.",
                doc["path"]
            );
        }
    }
    let argument = args["assessment"]
        .as_str()
        .or_else(|| args["reason"].as_str())
        .unwrap_or_default();
    let evidence_request = args["evidence_request"]
        .as_str()
        .filter(|question| !question.trim().is_empty());
    result["status"] = json!(if approving && evidence_request.is_none() {
        "verified"
    } else {
        "revise"
    });
    result["summary"] = json!(if approving && evidence_request.is_none() {
        format!("{argument}\n\n{text}")
    } else {
        argument.to_owned()
    });
    result["checks"] = Value::Array(checks);
    if let Some(rows) = args.get("coverage") {
        result["coverage"] = rows.clone();
    }
    if let Some(findings) = args.get("findings").filter(|value| value.is_array()) {
        result["findings"] = findings.clone();
    }
    if let Some(resolutions) = args.get("resolutions").filter(|value| value.is_array()) {
        result["resolutions"] = resolutions.clone();
    }
    if let Some(question) = evidence_request {
        result["evidence_request"] = json!(question);
    }
    Ok(result)
}

fn supervise(context: &Value, text: &str, calls: &[Call<'_>]) -> Result<Value> {
    if calls.is_empty() && super::is_consult(context) {
        return Ok(json!({"status":"guide","summary":text,"instruction":text}));
    }
    let mut primary = None;
    let mut decisions = serde_json::Map::new();
    for &(name, args) in calls {
        let mut decision = args.clone();
        let fields = decision
            .as_object_mut()
            .context("Missing review decision.")?;
        let target = fields.remove("target");
        if target.is_some() {
            super::body(&args["summary"], "review summary")?;
        }
        fields.entry("summary").or_insert_with(|| json!(text));
        decision["status"] = match name {
            "accept_contribution" => {
                super::body(&decision["adopted"], "adopted")?;
                json!("accept")
            }
            "guide_researcher" => {
                super::body(&decision["instruction"], "instruction")?;
                json!("guide")
            }
            _ => bail!("Unexpected review action."),
        };
        if let Some(target) = target {
            let id = target.as_str().context("Missing review target.")?;
            ensure!(
                super::batch_target(context, id)
                    && decisions.insert(id.to_owned(), decision).is_none(),
                "Unknown or duplicate review target."
            );
        } else {
            ensure!(
                primary.replace(decision).is_none(),
                "Duplicate primary review."
            );
        }
    }
    let mut result =
        primary.context("Review requires acceptance or a request for further research.")?;
    if !decisions.is_empty() {
        result["decisions"] = Value::Object(decisions);
    }
    Ok(result)
}

/// Documents an approval still needs to check before calling approve_review.
/// Returns need nothing else.
pub(crate) fn decision_gaps(full: &Value, actions: &[Value], approve: bool) -> Vec<String> {
    let mut gaps = Vec::new();
    if approve {
        for doc in crate::array_items(&full["untrusted_candidate_documents"]) {
            let path = &doc["path"];
            let read = actions
                .iter()
                .any(|a| a["name"] == "check_document" && review::valid_check(doc, &a["args"]));
            if !read {
                gaps.push(format!("check_document {path}"));
            }
        }
    }
    gaps
}

#[test]
fn acceptance_describes_the_current_deliverable() -> Result<()> {
    let criterion = "Verify each cited page against the original report.";
    for phase in ["brainstorm_overall", "brainstorm_synthesize"] {
        let context = json!({});
        let ops = tools(phase, true, &context);
        let description = ops
            .iter()
            .find(|op| op["name"] == "add_acceptance")
            .and_then(|op| op["description"].as_str())
            .unwrap();
        assert!(description.contains("current deliverable"));
        assert!(!description.contains("handoff"));
        let result = complete(
            phase,
            true,
            &context,
            "Ready",
            &[
                json!({"name":"add_acceptance","args":{"text":criterion}}),
                json!({"name":"request_review","args":{}}),
            ],
        )?;
        assert_eq!(result["implementation_acceptance"], json!([criterion]));
        assert_eq!(result["review_required"], true);
    }
    Ok(())
}

#[test]
fn assignments_use_only_frozen_roles_and_explicit_references() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let task = store.write(|db| db.add_topic("Compare options."))?;
    let mut ctx = json!({});
    let dispatch = |context: &Value, args: Value| {
        dispatch_plan(
            "brainstorm_overall",
            context,
            &[json!({"name":"delegate_task","args":args})],
        )
    };
    assert!(dispatch(&ctx, json!({"task":"Check"})).is_err());
    crate::orchestration::delegation::configure_workflow(&task, &mut ctx)?;
    let roles = task.workflow_definition()?["roles"].as_object().unwrap();
    for role in roles.keys() {
        let result = dispatch(&ctx, json!({"task":"Check","role":role}));
        if task.workflow_definition()?["entry"] == *role {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("self_call_limit=0")
            );
            continue;
        }
        let job = result?;
        assert_eq!(job["analysts"][0]["workflow_role"], *role);
        assert_eq!(job["analysts"][0]["role"], *role);
        super::validate("brainstorm_overall", &job, true, &ctx)?;
    }
    let assigned = dispatch(
        &ctx,
        json!({"task":"Check","role":"critic","references":[{"path":"spec.md"}]}),
    )?;
    assert_eq!(
        assigned["analysts"][0]["references"],
        json!([{"path":"spec.md"}])
    );
    let mut incomplete = assigned.clone();
    incomplete["analysts"][0]
        .as_object_mut()
        .unwrap()
        .remove("role");
    assert!(super::validate("brainstorm_overall", &incomplete, true, &ctx).is_err());
    let generic = dispatch(&ctx, json!({"task":"Check"}))?;
    assert!(generic["analysts"][0]["workflow_role"].is_null());
    assert!(generic["analysts"][0].get("references").is_none());
    for invalid in [
        json!({"role":"missing"}),
        json!({"role":null}),
        json!({"perspective":"critic"}),
        json!({"independent":true}),
        json!({"context":true}),
        json!({"effort":{"thinking":"high"}}),
        json!({"references":[{"text":"private history"}]}),
        json!({"role":"web_researcher","references":[{"path":"private.md"}]}),
    ] {
        assert!(dispatch(&ctx, crate::patch(&json!({"task":"Check"}), invalid)).is_err());
    }
    ctx["untrusted_framing"] = assigned;
    ctx["available_analysts"] = json!(["analyst-0"]);
    let mut question = json!({"target":"analyst-0","status":"probe","question":"Any counterexample?","summary":"Check again"});
    super::validate("brainstorm_synthesize", &question, true, &ctx)?;
    question["target"] = json!("analyst-1");
    assert!(super::validate("brainstorm_synthesize", &question, true, &ctx).is_err());
    Ok(())
}

#[test]
fn decisions_use_only_the_workflow_request_schema() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let task = store.write(|db| db.add_topic("Choose a direction."))?;
    let mut context = json!({});
    crate::orchestration::delegation::configure_workflow(&task, &mut context)?;
    let schemas = crate::workflow::tools::schemas(&task);
    let decision = schemas
        .iter()
        .find(|op| op["name"] == "request_decision")
        .unwrap();
    assert_eq!(decision["parameters"]["required"], json!(["questions"]));
    for phase in ["brainstorm_overall", "brainstorm_synthesize"] {
        assert!(
            tools(phase, true, &context)
                .iter()
                .all(|op| op["name"] != "request_decision")
        );
        let old =
            json!({"name":"request_decision","args":{"question":"Which?","options":["A","B"]}});
        assert!(complete(phase, true, &context, "Decide", &[old]).is_err());
        assert!(
            super::validate(
                phase,
                &json!({"status":"ask","summary":"Decide"}),
                true,
                &context
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn research_evidence_requires_a_settled_rpc_reply() {
    let ctx = json!({"purpose":"independent","assignment":{"independent":true}});
    assert!(tools("research_analyze", true, &ctx).is_empty());
    assert!(complete("research_analyze", true, &ctx, "Unverified report", &[]).is_err());
}

fn append(result: &mut Value, key: &str, item: Value) {
    let array = result
        .as_object_mut()
        .unwrap()
        .entry(key)
        .or_insert_with(|| json!([]));
    array.as_array_mut().unwrap().push(item);
}
