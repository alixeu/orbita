//! Successful Pi actions carry intent. The final message carries the explanation.
//! The scheduler validates the assembled plan, permissions and receipts before use.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::contract::review::{requires_test_risk_reviews, uses_checklist};
use crate::{orchestration::delegation, settings::spec_from_text, string};

pub(crate) fn tools(phase: &str, context: &Value) -> Vec<Value> {
    let mut tools = Vec::new();
    let can_delegate = context["can_delegate"] == true;
    let mut add = |name: &str, description: &str, required: &[&str], properties: Value| {
        tools.push(crate::orchestration::tools::tool(
            name,
            description,
            properties,
            required,
        ));
    };
    let text = json!({"type":"string","minLength":1});
    let number = json!({"type":"integer","minimum":1});
    let paths = json!({"type":"array","minItems":1,"uniqueItems":true,"items":text});
    let slug = json!({"type":"string","maxLength":48,"pattern":"^[a-z]+(-[a-z]+)*$"});
    let planning = phase == "plan";
    if planning && context["needs_branch_slug"] == true {
        add(
            "name_branch",
            "Assign a short English branch name for this task.",
            &["slug"],
            json!({"slug":slug}),
        );
    }
    if matches!(phase, "review" | "pr_review") {
        add(
            "approve_review",
            "The available evidence supports approving this review.",
            &[],
            json!({}),
        );
        add(
            "request_changes",
            "Request fixes for blocking issues and explain the basis in the final reply.",
            &[],
            json!({}),
        );
    }
    match phase {
        "scout" => add(
            "report_defect",
            "Register a fixable code defect. Describe the fix and expected behavior in natural language and list the existing affected files.",
            &["task", "paths"],
            json!({"task":text,"title":text,"paths":paths}),
        ),
        "plan" => {
            if !crate::engine::formal_acceptance(&context["acceptance_items"]) {
                add(
                    "add_acceptance",
                    "Register one explicit, verifiable user requirement per call on a single line. Never invent requirements.",
                    &["text"],
                    json!({"text":text}),
                );
            }
            if let Some(checks) = context["regression_checks"]
                .as_array()
                .filter(|s| !s.is_empty())
            {
                add(
                    "plan_regression",
                    "Schedule a regression check and independent test files. Enable test_first when the failure must be observed first.",
                    &["check", "test_paths"],
                    json!({"check":{"type":"string","enum":checks},
                        "test_paths":paths,"test_first":{"type":"boolean"}}),
                );
            }
        }
        "implement" => {
            if context["can_replan"] == true {
                add(
                    "request_replan",
                    "Request a revised plan. Explain what changed and why in reason. Use this action alone.",
                    &["reason"],
                    json!({"reason":text}),
                );
            }
            add(
                "save_progress",
                "Only part of the change can be completed this turn. Save a checkpoint and continue implementation in the next turn.",
                &[],
                json!({}),
            );
        }
        "review" if uses_checklist(context) || requires_test_risk_reviews(context) => {
            if uses_checklist(context)
                && let Some(items) = context["acceptance_items"].as_array()
            {
                let ids = items.iter().map(|item| &item["id"]).collect::<Vec<_>>();
                let detailed = context["complex_review"] == true;
                let mut required = vec!["id", "state", "summary"];
                if detailed {
                    required.extend(["counterexample", "delivery"]);
                }
                add(
                    "review_acceptance",
                    "Assess one requirement. For verified, cite a passing functional check, check+assertion, assertions array, or path+line covered by read. Give the counterexample tested and concrete delivery location for complex reviews. Mark a scope cut tradeoff_pending until the user decides.",
                    &required,
                    json!({"id":{"type":"integer","enum":ids},
                        "state":{"type":"string","enum":["verified","failed","unverified","partial","tradeoff_pending"]},
                        "counterexample":text,"delivery":text,
                        "summary":text,"check":text,"assertion":text,
                        "assertions":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,
                            "required":["check","assertion"],"properties":{"check":text,"assertion":text}}},
                        "path":text,"line":number}),
                );
                let mut fields = vec!["severity", "path", "line", "summary", "fix"];
                if detailed {
                    fields.extend(["goal_id", "failing_input", "expected", "actual", "evidence"]);
                }
                add(
                    "record_finding",
                    "Record one quality issue, its impact, and a repair recommendation.",
                    &fields,
                    json!({"severity":{"type":"string","enum":["blocking","advisory"]},
                        "goal_id":{"type":"integer","enum":ids},"failing_input":text,"expected":text,
                        "actual":text,"evidence":text,"path":text,"line":number,"summary":text,"fix":text}),
                );
                if let Some(prior) = context["untrusted_review_findings"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                {
                    let receipts = prior
                        .iter()
                        .map(|item| &item["receipt_id"])
                        .collect::<Vec<_>>();
                    add(
                        "resolve_finding",
                        "Recheck each receipt exactly once. Cite current read or functional check evidence. Reject only with counterevidence. Uphold unresolved defects. Use accepted_change only for an exact receipt listed under accepted_changes. Other scope changes require a user decision.",
                        &["receipt_id", "outcome", "evidence"],
                        json!({"receipt_id":{"type":"string","enum":receipts},
                            "outcome":{"type":"string","enum":["fixed","reject","uphold","needs_user","accepted_change"]},
                            "evidence":text,"check":text,"assertion":text,"path":text,"line":number}),
                    );
                }
                if detailed
                    && context["review_direction"] != "supplement"
                    && context["review_direction"] != "reconciliation"
                {
                    add(
                        "request_review_evidence",
                        "Ask a fresh independent reviewer to test a specific counterexample for this goal. Submit your initial verdict too, marking missing evidence unverified.",
                        &["goal_id", "question"],
                        json!({"goal_id":{"type":"integer","enum":ids},"question":text}),
                    );
                }
            }
            if requires_test_risk_reviews(context)
                && let Some(risks) = context["test_risks"].as_array().filter(|s| !s.is_empty())
            {
                add(
                    "review_test_risk",
                    "Explain how the specific assertion preserves coverage, or why the specification explicitly requires this test to change.",
                    &["id", "disposition", "reason"],
                    json!({"id":{"type":"integer","minimum":1,"maximum":risks.len()},
                        "disposition":{"type":"string","enum":["coverage_preserved","spec_correction"]},"reason":text}),
                );
            }
        }
        "pr_review" => {
            if let Some(count) = context["anchor_count"].as_u64().filter(|n| *n > 0) {
                add(
                    "comment_line",
                    "Comment publicly using the supplied diff anchor ID. Use problem for a required fix.",
                    &["anchor", "kind", "body"],
                    json!({"anchor":{"type":"integer","minimum":1,"maximum":count},
                        "kind":{"type":"string","enum":["problem","risk","verified"]},"body":text}),
                );
            }
            if let Some(open) = context["open_problems"]
                .as_array()
                .filter(|s| !s.is_empty())
            {
                let ids = open.iter().map(|item| &item["id"]).collect::<Vec<_>>();
                add(
                    "resolve_thread",
                    "Confirm that the current commit fixes the issue in this discussion.",
                    &["id"],
                    json!({"id":{"type":"string","enum":ids}}),
                );
            }
        }
        _ => {}
    }
    if planning && can_delegate {
        tools.extend(delegation::tool(context));
        if context["untrusted_submission_directory"].is_string() {
            tools.extend(delegation::follow_up(context));
            tools.push(crate::orchestration::submissions::read_submission_schema());
        }
    }
    tools
}

fn task_spec(args: &Value) -> Result<Value> {
    let mut spec = spec_from_text(string(args, "task")?)?;
    if let Some(title) = args.get("title") {
        spec["title"] = title.clone();
    }
    Ok(spec)
}

fn plan(context: &Value, text: &str, actions: &[Value]) -> Result<Value> {
    if let [action] = actions
        && action["name"] == "follow_up"
    {
        return Ok(crate::patch(
            &action["args"],
            json!({"status":"probe","summary":text}),
        ));
    }
    let mut children = Vec::new();
    let mut researchers = Vec::new();
    let mut acceptance = Vec::new();
    let mut result = json!({"summary":text});
    for action in actions {
        let args = &action["args"];
        match string(action, "name")? {
            "delegate_task" => {
                ensure!(
                    context["can_delegate"] == true,
                    "This task cannot be split."
                );
                let role = delegation::parse(context, args)?;
                if delegation::is_research(context, &role) {
                    let mut job = crate::orchestration::delegation::research_job(
                        context,
                        &role,
                        args,
                        researchers.len(),
                    )?;
                    crate::orchestration::delegation::bind_delegation(context, action, &mut job)?;
                    researchers.push(job);
                    continue;
                }
                let mut child = spec_from_text(string(args, "task")?)?;
                crate::orchestration::delegation::bind_delegation(context, action, &mut child)?;
                child["role"] = json!(role);
                child["workflow_role"] = args["role"].clone();
                if let Some(references) = args.get("references") {
                    child["references"] = references.clone();
                }
                children.push(child);
            }
            "add_acceptance" => {
                let item = crate::settings::task_text(&args["text"], "acceptance item")?;
                ensure!(item.lines().count() == 1, "Register one item per call.");
                acceptance.push(item);
            }
            "name_branch" => {
                ensure!(
                    result.get("branch_slug").is_none(),
                    "Duplicate branch name."
                );
                result["branch_slug"] = args["slug"].clone();
            }
            "plan_regression" => {
                ensure!(
                    result.get("regression").is_none(),
                    "Duplicate regression plan."
                );
                result["regression"] = args.clone();
                if args.get("test_first").is_none() {
                    result["regression"]["test_first"] = json!(false);
                }
            }
            _ => bail!("Submit a research follow-up separately from other actions."),
        }
    }
    if !researchers.is_empty() {
        ensure!(
            researchers.len() == actions.len(),
            "Submit research assignments separately from implementation and other actions."
        );
        return Ok(json!({"status":"frame","summary":text,"analysts":researchers}));
    }
    if !acceptance.is_empty() {
        result["acceptance_items"] =
            crate::brainstorming::numbered_acceptance(&json!(acceptance.join("\n")))?;
    }
    let split = !children.is_empty();
    if split {
        ensure!(
            result.get("regression").is_none(),
            "A split delegates file and regression planning to its children."
        );
        result["status"] = json!("split");
        result["subtasks"] = Value::Array(children);
    } else {
        result["paths"] = json!([]);
        result["status"] = json!("planned");
    }
    Ok(result)
}

fn review(phase: &str, context: &Value, text: &str, actions: &[Value]) -> Result<Value> {
    let mut prior_decision = None;
    let mut verdict = None;
    let mut acceptance = Vec::new();
    let mut dispositions = Vec::new();
    let mut requests = Vec::new();
    let mut findings = Vec::new();
    let mut risks = Vec::new();
    let mut comments = Vec::new();
    let mut resolved = Vec::new();
    for action in actions {
        let args = &action["args"];
        match string(action, "name")? {
            name @ ("approve_review" | "request_changes") => {
                if phase == "review" && prior_decision == Some((name, args)) {
                    continue;
                }
                ensure!(verdict.is_none(), "Multiple review decisions.");
                prior_decision = Some((name, args));
                verdict = Some(if name == "approve_review" {
                    "approve"
                } else {
                    "reject"
                });
            }
            "review_acceptance" => {
                let mut item =
                    json!({"id":args["id"],"state":args["state"],"summary":args["summary"]});
                for key in ["check", "assertion", "assertions", "path", "line"] {
                    if let Some(value) = args.get(key) {
                        item["evidence"][key] = value.clone();
                    }
                }
                for field in ["counterexample", "delivery"] {
                    if let Some(value) = args.get(field) {
                        item[field] = value.clone();
                    }
                }
                acceptance.push(item);
            }
            "resolve_finding" => dispositions.push(args.clone()),
            "request_review_evidence" => requests.push(args.clone()),
            "record_finding" => findings.push(args.clone()),
            "review_test_risk" => risks.push(args.clone()),
            "comment_line" => comments.push(args.clone()),
            "resolve_thread" => resolved.push(args["id"].clone()),
            _ => bail!("Unexpected review action."),
        }
    }
    let status = verdict.context("Missing explicit review decision.")?;
    let mut result = json!({"status":status,"summary":text});
    if phase == "pr_review" {
        result["comments"] = Value::Array(comments);
        result["resolved"] = Value::Array(resolved);
    } else {
        if uses_checklist(context)
            && let Some(items) = context["acceptance_items"].as_array()
        {
            // A blocking defect can end a natural-language review early. Never
            // infer verification of the other requirements from that decision.
            if status == "reject" && context["structured_review"] != true {
                for item in items {
                    if !acceptance.iter().any(|entry| entry["id"] == item["id"]) {
                        acceptance.push(json!({"id":item["id"],"state":"unverified",
                            "summary":"Review returned without a verification result for this item."}));
                    }
                }
            }
            result["acceptance"] = Value::Array(acceptance);
            result["findings"] = Value::Array(findings);
            if !dispositions.is_empty() {
                result["dispositions"] = Value::Array(dispositions);
            }
            if !requests.is_empty() {
                result["evidence_requests"] = Value::Array(requests);
            }
        }
        if status == "approve" && requires_test_risk_reviews(context) {
            result["test_risk_reviews"] = Value::Array(risks);
        }
    }
    Ok(result)
}

pub(super) fn complete(
    phase: &str,
    context: &Value,
    text: &str,
    actions: &[Value],
) -> Result<Value> {
    ensure!(
        !text.trim().is_empty() && !text.contains('\0'),
        "Missing final Markdown response."
    );
    let available = tools(phase, context);
    for action in actions {
        let name = string(action, "name")?;
        ensure!(
            action["args"].is_object() && available.iter().any(|t| t["name"] == name),
            "Unexpected {phase} action {name}."
        );
    }
    match phase {
        "plan" => return plan(context, text, actions),
        "review" | "pr_review" => return review(phase, context, text, actions),
        "implement" if actions.is_empty() => {
            return Ok(json!({"status":"candidate","summary":text}));
        }
        "scout" if actions.is_empty() => return Ok(json!({"status":"skip","summary":text})),
        _ => {}
    }
    let [action] = actions else {
        bail!("Expected one {phase} action.")
    };
    let args = &action["args"];
    Ok(match string(action, "name")? {
        "request_replan" => {
            ensure!(
                args.as_object().is_some_and(|args| args.len() == 1),
                "A replan request takes only a reason."
            );
            let reason = crate::settings::task_text(&args["reason"], "replan reason")?;
            json!({"status":"replan","summary":text,"reason":reason})
        }
        "save_progress" => json!({"status":"progress","summary":text}),
        "report_defect" => {
            let mut spec = task_spec(args)?;
            spec["status"] = json!("found");
            spec["paths"] = args["paths"].clone();
            spec["evidence"] = json!(text);
            spec
        }
        name => bail!("Unexpected {phase} action {name}."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pi::contract, settings::Settings};

    fn action(name: &str, args: Value) -> Value {
        json!({"name": name, "args": args})
    }

    fn planner_context() -> Result<Value> {
        let (_dir, store) = crate::test_support::store()?;
        let task = store.write(|db| db.add_description("Develop"))?;
        let mut context = json!({});
        crate::orchestration::delegation::configure_workflow(&task, &mut context)?;
        Ok(context)
    }

    #[test]
    fn workflow_development_routes_checked_work_and_research_without_project_profiles() -> Result<()>
    {
        let (dir, store) = crate::test_support::store()?;
        let settings = Settings::from_project_text(dir.path(), "[pi]", dir.path())?;
        let snapshot = crate::workflow::builtin(crate::store::TaskMode::Development)?;
        let task = store.write(|db| {
            db.add_local(
                &spec_from_text("Deliver feature")?,
                json!({"agent_workflow":snapshot}),
            )
        })?;
        let mut context = json!({});
        crate::orchestration::delegation::configure_workflow(&task, &mut context)?;
        assert_eq!(context["can_delegate"], true);
        let mut integrating = crate::patch(
            &context,
            json!({"can_delegate":false, "integration_candidate":"checked-head"}),
        );
        crate::orchestration::delegation::configure_workflow(&task, &mut integrating)?;
        assert_eq!(integrating["can_delegate"], false);
        assert!(
            !tools("plan", &integrating)
                .iter()
                .any(|tool| tool["name"] == "delegate_task")
        );
        assert!(
            complete(
                "plan",
                &integrating,
                "Retry",
                &[action("delegate_task", json!({"task":"Split again"}))]
            )
            .is_err()
        );
        let refs = json!([{"thread_id":"parent","message_id":"msg-17"}]);
        assert_eq!(context["native_search_roles"], json!(["web_researcher"]));
        for role in ["web_researcher", "researcher"] {
            let input = json!({"role":role, "task":"Check the public API", "references":refs});
            let result = delegation::parse(&context, &input);
            assert_eq!(result.is_err(), role == "web_researcher");
        }
        delegation::parse(
            &context,
            &json!({"role":"web_researcher", "task":"Check the public API", "references":[]}),
        )?;
        let dispatch = |args: Value| {
            complete(
                "plan",
                &context,
                "Delegate",
                &[action("delegate_task", args)],
            )
        };
        let plan = dispatch(
            json!({"task":"Implement the adapter","role":"implementer","references":refs}),
        )?;
        assert_eq!(plan["status"], "split");
        assert_eq!(plan["subtasks"][0]["workflow_role"], "implementer");
        assert_eq!(plan["subtasks"][0]["references"], refs);
        contract::validate("plan", &plan, &settings, dir.path(), &context, false)?;
        assert!(
            contract::validate("plan", &plan, &settings, dir.path(), &Value::Null, false).is_err()
        );
        let mut bad = plan.clone();
        bad["subtasks"][0]["role"] = json!("unknown");
        assert!(contract::validate("plan", &bad, &settings, dir.path(), &context, false).is_err());
        let parent = store.write(|db| {
            let run = db.start(&task)?;
            db.split_task(
                &task,
                plan["subtasks"].as_array().unwrap(),
                json!({"base":"sha","planner_session_file":"/private"}),
                json!({}),
                &run,
            )
        })?;
        let child = store.get(string(&parent.data, "active_child")?)?;
        assert!(child.can_delegate());
        assert_eq!(child.data["agent_workflow"], snapshot);
        assert_eq!(child.data["agent_workflow_digest"], snapshot["digest"]);
        assert_eq!(child.replan_data(true)["references"], refs);
        let mut ctx = json!({});
        crate::orchestration::delegation::configure_workflow(&child, &mut ctx)?;
        assert_eq!(ctx["references"], refs);
        assert_eq!(
            crate::workflow::roles::resolve(&child, "plan", &ctx)?.as_deref(),
            Some("implementer")
        );
        assert_eq!(
            crate::workflow::roles::resolve(&child, "implement", &ctx)?.as_deref(),
            Some("implementer")
        );
        for args in [
            json!({"task":"Check behavior","role":"researcher"}),
            json!({"task":"Check public documentation","role":"web_researcher"}),
            json!({"task":"Collect evidence"}),
        ] {
            let frame = complete(
                "plan",
                &ctx,
                "Investigate",
                &[action("delegate_task", args.clone())],
            )?;
            crate::orchestration::research::validate(&frame, &ctx)?;
            assert_eq!(
                frame["analysts"][0].get("workflow_role"),
                Some(&args["role"])
            );
            assert!(frame["analysts"][0].get("references").is_none());
        }
        let next = store.write(|db| {
            let run = db.start(&child)?;
            db.split_task(
                &child,
                &[spec_from_text("Integrate tests")?],
                json!({"base":"sha","planner_session_file":"/nested-private"}),
                json!({}),
                &run,
            )
        })?;
        let grandchild = store.get(string(&next.data, "active_child")?)?;
        assert_eq!(grandchild.data["agent_workflow"], snapshot);
        assert_eq!(grandchild.data["agent_workflow_digest"], snapshot["digest"]);
        assert_eq!(grandchild.data.get("workflow_role"), Some(&Value::Null));
        assert!(grandchild.data.get("references").is_none());
        for data in [&child.data, &grandchild.data] {
            assert!(data.get("context_mode").is_none());
            assert!(data.get("preceding_deliveries").is_none());
            assert!(data.get("planner_session_file").is_none());
            assert!(data.get("fork_source_session").is_none());
        }
        assert_eq!(
            crate::workflow::roles::resolve(&grandchild, "implement", &json!({}))?,
            None
        );
        assert_eq!(
            store
                .read(|db| db.development_ancestors(&grandchild, true))?
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn prose_does_not_drive_state_or_replace_a_decision() -> Result<()> {
        let context = json!({});
        let text = format!(
            "## request_changes\n\n{}\n\n{{\"status\":\"approve\"}}",
            "长篇分析 ".repeat(5000)
        );
        let candidate = complete("implement", &context, &text, &[])?;
        assert_eq!(candidate, json!({"status":"candidate","summary":text}));
        assert_eq!(complete("scout", &context, &text, &[])?["status"], "skip");
        assert!(complete("implement", &context, "  ", &[]).is_err());
        let approve = action("approve_review", json!({}));
        let reject = action("request_changes", json!({}));
        let ask = action(
            "request_decision",
            json!({"options":["保留兼容","启用新接口"]}),
        );
        for phase in ["review", "pr_review"] {
            assert!(complete(phase, &context, &text, &[]).is_err());
            assert!(complete(phase, &context, &text, &[approve.clone(), reject.clone()]).is_err());
        }
        assert!(complete("review", &context, &text, std::slice::from_ref(&ask)).is_err());
        assert!(complete("review", &context, &text, &[approve, ask]).is_err());
        Ok(())
    }

    #[test]
    fn optional_plan_acceptance_and_strategy_replan() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = Settings::from_text(
            "[project]\nallowed_paths=['src/*']\n[checks.unit]\nargv=['true']",
            dir.path(),
        )?;
        let validate = |phase, result: &Value| {
            contract::validate(phase, result, &settings, dir.path(), &Value::Null, false)
        };
        let empty = json!({});
        let add = |text| action("add_acceptance", json!({"text":text}));
        let items = [add("- Keep order"), add("Reject duplicates")];
        let simple = complete("plan", &empty, "Simple", &[])?;
        assert!(simple.get("acceptance_items").is_none());
        validate("plan", &simple)?;
        let plan = complete("plan", &empty, "Plan", &items)?;
        validate("plan", &plan)?;
        assert_eq!(
            plan["acceptance_items"],
            json!([{"id":1,"text":"Keep order"},{"id":2,"text":"Reject duplicates"}])
        );
        assert!(complete("plan", &plan, "Replace", &items).is_err());
        assert!(complete("plan", &empty, "Duplicate", &[add("A"), add("- A")]).is_err());
        assert!(complete("plan", &empty, "Blank", &[add(" ")]).is_err());

        let enabled = json!({"can_replan":true});
        let reason = "The failing trace bypasses the assumed parser.";
        let request = action("request_replan", json!({"reason":reason}));
        let calls = std::slice::from_ref(&request);
        assert!(complete("implement", &empty, "Stop", calls).is_err());
        assert!(complete("plan", &enabled, "Stop", calls).is_err());
        let replan = complete("implement", &enabled, "Stop", calls)?;
        assert_eq!(
            replan,
            json!({"status":"replan","summary":"Stop","reason":reason})
        );
        validate("implement", &replan)?;
        let mut invalid = replan;
        invalid["paths"] = json!(["src/file"]);
        assert!(validate("implement", &invalid).is_err());
        let paths = action(
            "request_replan",
            json!({"reason":reason,"paths":["src/file"]}),
        );
        assert!(complete("implement", &enabled, "Stop", &[paths]).is_err());
        let mixed = [request, action("save_progress", json!({}))];
        assert!(complete("implement", &enabled, "Stop", &mixed).is_err());
        let blank = action("request_replan", json!({"reason":" "}));
        assert!(complete("implement", &enabled, "Stop", &[blank]).is_err());
        Ok(())
    }

    #[test]
    fn plan_actions_keep_scope_and_regression_without_overriding_role_effort() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = Settings::from_text(
            "[project]\nallowed_paths=['src/*']\n[checks.unit]\nargv=['true']",
            dir.path(),
        )?;
        let context = json!({"regression_checks":["unit"], "needs_branch_slug":true,
            "thinking_choices":{"review":["medium"]}});
        let actions = [
            action(
                "plan_regression",
                json!({"check":"unit","test_paths":["src/test"],"test_first":true}),
            ),
            action("name_branch", json!({"slug":"answer-workflow"})),
        ];
        let text = "## 设计\n\n按输入校验。\n".repeat(1000);
        let available = tools("plan", &context);
        assert!(
            !available
                .iter()
                .any(|tool| tool["name"] == "choose_thinking")
        );
        let result = complete("plan", &context, &text, &actions)?;
        assert_eq!(result["summary"], text);
        assert_eq!(result["paths"], json!([]));
        assert_eq!(result["regression"]["test_first"], true);
        assert_eq!(result["branch_slug"], "answer-workflow");
        assert!(result.get("agent_strategy").is_none());
        let mut core = result.clone();
        core.as_object_mut().unwrap().remove("branch_slug");
        core.as_object_mut().unwrap().remove("regression");
        contract::validate("plan", &core, &settings, dir.path(), &Value::Null, false)?;
        Ok(())
    }

    #[test]
    fn identical_development_decision_is_idempotent_and_opposite_calls_never_approve() -> Result<()>
    {
        let approve = action("approve_review", json!({}));
        let reject = action("request_changes", json!({}));
        let context = json!({});
        let text = "Reviewed the candidate.";
        let result = complete(
            "review",
            &context,
            text,
            &[approve.clone(), approve.clone()],
        )?;
        assert_eq!(result["status"], "approve");
        assert!(complete("review", &context, text, &[approve.clone(), reject.clone()]).is_err());
        assert!(complete("review", &context, text, &[reject, approve]).is_err());
        Ok(())
    }

    #[test]
    fn review_actions_must_match_receipts_and_diff_scope() -> Result<()> {
        let mut context =
            json!({"structured_review":true,"test_risks":[{"id":1}],"acceptance_items":[{"id":1}]});
        let actions = [
            action(
                "review_acceptance",
                json!({"id":1,"state":"verified","summary":"核对断言","path":"src/test","line":8}),
            ),
            action(
                "review_test_risk",
                json!({"id":1,"disposition":"coverage_preserved","reason":"迁移测试仍覆盖边界。".repeat(100)}),
            ),
            action("approve_review", json!({})),
        ];
        let text = "### 审查\n\n逐项核对。\n".repeat(1000);
        let result = complete("review", &context, &text, &actions)?;
        assert!(contract::review::validate(&result, &context, &[]).is_err());
        let reads = [json!({"path":"src/test","first_line":8,"last_line":8,"truncated":false})];
        contract::review::validate(&result, &context, &reads)?;
        context["review_scope"] = json!({"index":1});
        assert!(complete("review", &context, &text, &actions).is_err());
        let pr = json!({"anchor_count":2,"open_problems":[{"id":"old"}]});
        let comments = [
            action(
                "comment_line",
                json!({"kind":"risk","anchor":2,"body":"需关注空输入。"}),
            ),
            action("approve_review", json!({})),
            action("resolve_thread", json!({"id":"old"})),
        ];
        let review = |actions: &[Value]| -> Result<()> {
            contract::validate_pr_review(&complete("pr_review", &pr, &text, actions)?, &pr)
        };
        assert!(review(&comments[..2]).is_err());
        review(&comments)
    }

    #[test]
    fn scout_and_branch_require_explicit_actions() -> Result<()> {
        let context = json!({});
        let found = complete(
            "scout",
            &context,
            "定位到重复计数。",
            &[action(
                "report_defect",
                json!({"task":"修复重复计数，保留顺序。","paths":["src/count"]}),
            )],
        )?;
        assert_eq!(found["evidence"], "定位到重复计数。");
        assert_eq!(found["objective"], "修复重复计数，保留顺序。");
        let name = action("name_branch", json!({"slug":"count-once"}));
        assert!(complete("plan", &context, "count-once", &[name]).is_err());
        let named = complete(
            "plan",
            &json!({"needs_branch_slug":true}),
            "命名完成。",
            &[action("name_branch", json!({"slug":"count-once"}))],
        )?;
        assert_eq!(named["branch_slug"], "count-once");
        Ok(())
    }

    #[test]
    fn review_exposes_risk_clearance_only_for_flagged_tests() -> Result<()> {
        assert!(
            !tools("review", &json!({}))
                .iter()
                .any(|t| t["name"] == "review_test_risk")
        );
        let risky_ctx = json!({"acceptance_items":[{"id":1}],"test_risks":[{"id":1}]});
        let risky_tools = tools("review", &risky_ctx);
        assert!(risky_tools.iter().any(|t| t["name"] == "review_test_risk"));
        let cleared = complete(
            "review",
            &risky_ctx,
            "已逐条核实测试变更未弱化覆盖。",
            &[
                action(
                    "review_test_risk",
                    json!({"id":1,"disposition":"coverage_preserved","reason":"替换为更严格断言。"}),
                ),
                action("approve_review", json!({})),
            ],
        )?;
        assert_eq!(cleared["status"], "approve");
        assert_eq!(cleared["test_risk_reviews"].as_array().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn planner_dispatches_research_separately_and_rejects_old_options() -> Result<()> {
        let context = planner_context()?;
        let research = action(
            "delegate_task",
            json!({"task":"Compare options","role":"researcher"}),
        );
        let dispatch = |actions: &[Value]| complete("plan", &context, "Investigate.", actions);
        let frame = dispatch(std::slice::from_ref(&research))?;
        assert_eq!(frame["status"], "frame");
        assert_eq!(frame["analysts"][0]["role"], "researcher");
        assert_eq!(frame["analysts"][0]["workflow_role"], "researcher");
        let implementation = action(
            "delegate_task",
            json!({"task":"Build storage","role":"implementer"}),
        );
        assert_eq!(
            dispatch(std::slice::from_ref(&implementation))?["status"],
            "split"
        );
        for other in [
            implementation,
            action("add_acceptance", json!({"text":"Keep order"})),
            action(
                "choose_thinking",
                json!({"role":"designer","thinking":"low","reason":"Routine"}),
            ),
        ] {
            assert!(dispatch(&[research.clone(), other]).is_err());
        }
        for args in [
            json!({"task":"Invalid profile","role":"missing"}),
            json!({"task":"Invalid context","context":"fork"}),
            json!({"task":"Invalid context","pass_context":false}),
            json!({"task":"Invalid effort","effort":{"thinking":"high","reason":"Design"}}),
            json!({"task":"Build storage","role":"implementer","review":true}),
        ] {
            assert!(dispatch(&[action("delegate_task", args)]).is_err());
        }
        let context = json!({"can_delegate":true});
        assert!(delegation::tool(&context).is_none());
        assert!(complete("plan", &context, "Disabled.", &[research]).is_err());
        Ok(())
    }

    #[test]
    fn canonical_plan_role_uses_task_capability_for_delegation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let settings = Settings::from_project_text(dir.path(), "[pi]", dir.path())?;
        let delegated = planner_context()?;
        let schema = &delegated["delegation_role_schema"];
        let delegate_tool = tools("plan", &delegated)
            .into_iter()
            .find(|tool| tool["name"] == "delegate_task")
            .unwrap();
        assert_eq!(&delegate_tool["parameters"]["properties"]["role"], schema);
        for role in [json!("review"), json!("missing"), Value::Null] {
            assert!(
                complete(
                    "plan",
                    &delegated,
                    "Delegate storage.",
                    &[action(
                        "delegate_task",
                        json!({"task":"Storage","role":role})
                    )],
                )
                .is_err()
            );
        }
        let split = complete(
            "plan",
            &delegated,
            "Deliver two independent increments.",
            &[
                action(
                    "delegate_task",
                    json!({"task":"Storage","role":"implementer","references":[{"path":"src/a"}]}),
                ),
                action("delegate_task", json!({"task":"API","role":"implementer"})),
                action("add_acceptance", json!({"text":"Preserve API order"})),
            ],
        )?;
        assert_eq!(split["acceptance_items"][0]["text"], "Preserve API order");
        assert_eq!(split["status"], "split");
        assert_eq!(split["subtasks"][0]["role"], "implementer");
        contract::validate("plan", &split, &settings, dir.path(), &delegated, false)?;
        assert_eq!(
            split["subtasks"][0]["references"],
            json!([{"path":"src/a"}])
        );
        assert!(split["subtasks"][1].get("references").is_none());
        Ok(())
    }
}
