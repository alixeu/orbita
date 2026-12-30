//! Development review receipts. A direction is reusable only for the same inputs and
//! check run. The final task transition is the sole effective decision.
use super::super::*;
use crate::array_items;
use crate::brainstorming::coverage;
use std::collections::{BTreeMap, BTreeSet};

const DIRECTIONS: [(&str, &str); 6] = [
    (
        "goals",
        "Trace each original requirement to delivered behavior. Test for omitted files, silently narrowed goals, changed measurement methods and unapproved tradeoffs.",
    ),
    (
        "evidence",
        "Try to falsify each claim. Recompute boundary cases from current tests and source, including missing inputs, failure recovery, test weakening and regressions.",
    ),
    (
        "delivery",
        "Inspect the complete diff, deployability, rollback, integration across children and modules, and operational safety. Verify each promised output exists.",
    ),
    (
        "security",
        "Test permission boundaries, unsafe inputs and unintended writes against this change.",
    ),
    (
        "compatibility",
        "Check upgrades, older data and callers, and recovery after interruption.",
    ),
    (
        "concurrency",
        "Check ordering, stale updates, idempotency and concurrent access under failure.",
    ),
];

// Keep the original array (and its digest) for receipts created before
// workflow continuations and repair inputs existed.
fn bind_inputs(task: &Task, fields: Value) -> Value {
    let mut inputs = serde_json::Map::new();
    for key in ["workflow_source", "review_input"] {
        if let Some(value) = task.data.get(key) {
            inputs.insert(key.into(), value.clone());
        }
    }
    if inputs.is_empty() {
        fields
    } else {
        Value::Array(vec![fields, Value::Object(inputs)])
    }
}

fn binding(task: &Task) -> Result<String> {
    // Validate the digest against the frozen definition before binding the review.
    task.workflow_definition()?;
    let data = &task.data;
    Ok(digest(&bind_inputs(
        task,
        json!([
            task.id,
            task.revision,
            data["agent_workflow"]["digest"],
            task.spec,
            task.decision_context(),
            data["operator_guidance"],
            data["development_scope_requests"],
            data["base"],
            data["candidate"],
            data["policy"],
            data["validation"],
            data["required_assertions"],
            data["children"],
            data["plan"],
            data["allowed"],
            data["agent_strategy"],
            data["acceptance_items"],
            data["approved_design"],
            data["regression"],
            data["preceding_deliveries"],
            data["brainstorm_issues"],
            data["brainstorm_goals"]
        ]),
    )))
}

fn evidence_matches(db: &Db<'_>, task: &Task, record: &Value) -> Result<bool> {
    let inputs = review_inputs(db, task)?;
    Ok(evidence_key(db, task, &inputs)? == record["evidence_digest"])
}

// A rejection is bound to the inputs. Cached judgments also require the same check cycle.
fn evidence_key(db: &Db<'_>, task: &Task, inputs: &str) -> Result<String> {
    let cycle: i64 = db.scalar(
        "SELECT coalesce(max(id),0) FROM events WHERE task_id=? AND kind='checks_passed'",
        [&task.id],
    )?;
    Ok(digest(&json!([inputs, cycle])))
}

fn review_inputs(db: &Db<'_>, task: &Task) -> Result<String> {
    // The frozen source cannot report amendments or withdrawn approvals.
    crate::workflow::continuation::require_source(db, task)?;
    let ancestors = db.development_ancestors(task, !task.terminal())?;
    // Accepted siblings advance checkpoint and allowed paths. Keep stable
    // assignment constraints bound without invalidating predecessors on progress.
    let parent = (!ancestors.is_empty()).then(|| {
        digest(&json!(
            ancestors
                .iter()
                .map(|a| bind_inputs(
                    a,
                    json!([
                        a.id,
                        a.revision,
                        a.spec,
                        a.decision_context(),
                        a.data["operator_guidance"],
                        a.data["approved_design"],
                        a.data["acceptance_items"],
                        a.data["implementation_paths"],
                        a.data["base"],
                        a.data["policy"],
                        a.data["plan"]
                    ])
                ))
                .collect::<Vec<_>>()
        ))
    });
    let cursor = if task.data["work_state"].is_object() {
        Some(crate::orchestration::mailbox::evidence_cursor(db, task)?)
    } else {
        None
    };
    Ok(digest(&json!([binding(task)?, parent, cursor])))
}

fn goals(task: &Task, complex: bool) -> Value {
    let mut items = task.data["acceptance_items"].clone();
    if !complex && super::super::formal_acceptance(&items) {
        return items;
    }
    let mut list = items.take().as_array().cloned().unwrap_or_default();
    let mut id = list
        .iter()
        .filter_map(|i| i["id"].as_u64())
        .max()
        .unwrap_or_default();
    for source in [
        Some(coverage::request_text(task)),
        task.spec["acceptance_criteria"]
            .as_str()
            .filter(|s| *s != crate::settings::DEFAULT_ACCEPTANCE)
            .map(str::to_owned),
    ]
    .into_iter()
    .flatten()
    {
        for line in source.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if !list.iter().any(|i| i["text"] == line) {
                id += 1;
                list.push(json!({"id":id,"text":line,"priority":list.len()+1}));
            }
        }
    }
    Value::Array(list)
}

fn plan(task: &Task, paths: &[String]) -> (usize, Vec<&'static str>) {
    let risk = coverage::classify(task);
    let mut reasons = risk.reasons;
    let modules = paths
        .iter()
        .map(
            |path| match Path::new(path).extension().and_then(|ext| ext.to_str()) {
                Some("rs" | "py" | "js" | "ts" | "go" | "java" | "cpp" | "c" | "swift" | "kt") => {
                    path.as_str()
                }
                _ => path.rsplit_once('/').map_or("", |(dir, _)| dir),
            },
        )
        .collect::<BTreeSet<_>>();
    if modules.len() > 1 {
        reasons.push("cross_module_diff");
    }
    if array_items(&task.data["children"]).count() > 1 {
        reasons.push("child_integration");
    }
    if paths.iter().any(|p| {
        p.split('/')
            .any(|s| matches!(s, "migrations" | "migration"))
    }) {
        reasons.push("migration_diff");
    }
    let count = if reasons.is_empty() && !risk.complex {
        1
    } else {
        risk.required_sessions.max(3)
    };
    (count, reasons)
}

// Additional explicitly requested independent judgments must have a concrete
// subject. Never pad the count with copies of an earlier instruction.
fn questions(task: &Task, count: usize) -> Vec<(String, String)> {
    if count == 1 {
        return vec![("whole".into(), String::new())];
    }
    let mut questions = DIRECTIONS
        .iter()
        .take(count)
        .map(|&(name, question)| (name.to_owned(), question.to_owned()))
        .collect::<Vec<_>>();
    if count > questions.len() {
        // Different scopes can reuse the same review method, but never share
        // its session. Stop expanding once that scope has used every method.
        let risk = coverage::classify(task);
        while questions.len() < count {
            let index = questions.len();
            let assignment = risk.assignment(index);
            if assignment["ordinal"]
                .as_u64()
                .is_none_or(|n| n > DIRECTIONS.len() as u64)
            {
                break;
            }
            let (name, question) = DIRECTIONS[index % DIRECTIONS.len()];
            questions.push((format!("{name}-{}", index + 1), question.to_owned()));
        }
    }
    if count > questions.len() {
        for goal in array_items(&goals(task, true)).take(count - questions.len()) {
            let id = &goal["id"];
            questions.push((format!("goal-{id}"),format!("For requirement {id}, construct the smallest input that passes current checks while violating the requirement. Check whether the candidate rules it out.")));
        }
    }
    if count > questions.len() {
        for name in task.data["validation"]["checks"]
            .as_object()
            .into_iter()
            .flat_map(|checks| checks.keys())
            .take(count - questions.len())
        {
            questions.push((format!("check-{name}"),format!("Audit the registered check {name:?} for false positives and gaps in its assertions. Compare its observed output to the required behavior.")));
        }
    }
    questions
}

// Persist authenticated, redacted leads at call time. Neither a tool receipt nor
// an interrupted session can independently authorize a transition.
pub(crate) fn observe(
    rt: &Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    session: &str,
    token: &str,
    event: &Value,
) -> Result<()> {
    let name = event["toolName"].as_str().unwrap_or_default();
    if !matches!(
        name,
        "record_finding" | "review_acceptance" | "approve_review" | "request_changes"
    ) {
        return Ok(());
    }
    let details = &event["result"]["details"];
    let op = &details["operation"];
    if details["token"] != token || op["name"] != name || !op["args"].is_object() {
        return Ok(());
    }
    let call = string(event, "toolCallId")?;
    let mut body = op["args"].clone();
    crate::pi::redact_value(&mut body);
    let receipt = digest(&json!([context["evidence_digest"], session, name, body]));
    rt.store.write(|db| {
        ensure!(db.run_is_current(task,run)?,StaleTask(task.id.clone()));
        db.event("development_review_call",json!({"session":session,"call_id":call,"receipt_id":receipt,
            "head":context["candidate"],"direction":context["review_direction"],"evidence_digest":context["evidence_digest"],
            "scope":context["review_scope"],"tool":name,"body":body,"failed":event["isError"]!=false,"effective":false}),Some(task),Some(run))?;
        Ok(())
    })
}

fn issues(receipt: &Value) -> Vec<Value> {
    let mut bodies = array_items(&receipt["findings"])
        .cloned()
        .collect::<Vec<_>>();
    for item in array_items(&receipt["acceptance"]).filter(|i| {
        i["state"] != "verified"
            && i["summary"] != "Review returned without a verification result for this item."
    }) {
        bodies.push(patch(
            item,
            json!({"goal_id":item["id"],"severity":"blocking"}),
        ));
    }
    if receipt["verdict"] == "reject" && !bodies.iter().any(|item| item["severity"] == "blocking") {
        bodies.push(json!({"summary":receipt["summary"],"severity":"blocking"}));
    }
    bodies.into_iter().map(|body| json!({"receipt_id":digest(&json!([receipt["session"],receipt["head"],receipt["evidence_digest"],body])),
        "session":receipt["session"],"head":receipt["head"],"direction":receipt["direction"],"body":body})).collect()
}

pub(crate) fn require_approval(db: &Db<'_>, task: &Task, policy: &str) -> Result<()> {
    task.require_current_workspace()?;
    let event = db
        .event_bodies(&task.id, Some(task.revision), "candidate_approved", 1)?
        .pop();
    let review = &task.data["review"];
    ensure!(
        task.data["development_review_version"] == 1
            && review_matches(task, policy)
            && !db.pending_guidance(task)?
            && event.is_some_and(
                |e| e["review"] == *review && e["validation"] == task.data["validation"]
            ),
        "Task {} is missing a valid review receipt under the current policy.",
        task.id
    );
    validate_snapshot(db, task, review)
}

pub(crate) fn validate_snapshot(db: &Db<'_>, task: &Task, review: &Value) -> Result<()> {
    let current = db.get(&task.id)?;
    if current.data["children"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty())
    {
        let members =
            integration::accepted_children(db, &current, string(&current.data, "policy")?)?;
        ensure!(
            current.data["validation"]["integration"] == json!(members),
            "The integrated child receipts changed after validation."
        );
    }
    if current.data["work_state"].is_object() && review["verdict"] == "approve" {
        let gate = crate::orchestration::mailbox::approval_gate(db, &current)?;
        ensure!(
            gate.allowed,
            "Outstanding development research evidence: {}",
            gate.reasons.join(", ")
        );
    }
    ensure!(
        evidence_matches(db, &current, review)?
            && review["open_findings"] == json!(pending(db, &current, None)?),
        "Review evidence or findings changed before settlement."
    );
    Ok(())
}

fn pending(db: &Db<'_>, task: &Task, before: Option<&str>) -> Result<Vec<Value>> {
    // Replay calls before settled directions, in insertion order within each stream.
    let mut history = db.prepare(
        "SELECT kind, data FROM events WHERE task_id=? AND
         (kind='development_review_direction' OR
          (kind='development_review_call' AND json_extract(data,'$.tool') IN
           ('record_finding','review_acceptance','request_changes'))) ORDER BY id",
    )?;
    let mut rows = history.query([&task.id])?;
    let (mut events, mut calls) = (Vec::<Value>::new(), Vec::<Value>::new());
    while let Some(row) = rows.next()? {
        if row.get_ref(0)?.as_str()? == "development_review_direction" {
            events.push(row.get(1)?);
        } else {
            calls.push(row.get(1)?);
        }
    }
    let settled = events
        .iter()
        .map(|e| (&e["session"], &e["evidence_digest"]))
        .collect::<Vec<_>>();
    let mut open = BTreeMap::new();
    for call in calls {
        if settled.contains(&(&call["session"], &call["evidence_digest"]))
            || (call["tool"] == "review_acceptance" && call["body"]["state"] == "verified")
        {
            continue;
        }
        open.insert(string(&call, "receipt_id")?.to_owned(), call);
    }
    for event in events {
        if event["direction"] == "reconciliation"
            && before.is_some_and(|key| event["evidence_digest"] == key)
        {
            continue;
        }
        for issue in issues(&event) {
            open.insert(string(&issue, "receipt_id")?.to_owned(), issue);
        }
        for resolution in array_items(&event["dispositions"]) {
            if matches!(
                resolution["outcome"].as_str(),
                Some("fixed" | "reject" | "accepted_change")
            ) {
                open.remove(string(resolution, "receipt_id")?);
            }
        }
    }
    Ok(open.into_values().map(|item| {
        let body=&item["body"];
        patch(&item,json!({"id":item["receipt_id"],"kind":"development_review","owner":item["session"],
            "goal_id":body.get("goal_id").or_else(||body.get("id")),"severity":body["severity"],
            "summary":body["summary"].as_str().unwrap_or("Interrupted review request. Verify before settlement."),
            "action":"Recheck against the current candidate and record a disposition."}))
    }).collect())
}

pub(in crate::engine) enum Round {
    Complete(Value),
    Pause(String),
}

#[cfg(test)]
mod tests;

use crate::workspace::verify_frozen as frozen;

impl TaskRun<'_> {
    fn direction(
        &self,
        tree: &Path,
        context: &Value,
        change: &str,
        parts: Option<&[review::Part<'_>]>,
    ) -> Result<Value> {
        let task = self.task;
        let head = string(context, "candidate")?;
        frozen(tree, head)?;
        let key = digest(&json!([
            context,
            digest(&json!(change)),
            self.rt.settings.review_diff_limit
        ]));
        let cached = self.rt.store.read(|db| {
            ensure!(
                db.run_is_current(task, self.id)?
                    && evidence_matches(db, &db.get(&task.id)?, context)?,
                "Stale development review inputs."
            );
            db.latest_keyed_event(&task.id, "development_review_direction", &key)
        })?;
        if let Some(receipt) = cached {
            return Ok(receipt);
        }
        self.rt.guard()?;
        let direction = string(context, "review_direction")?;
        let mut input = context.clone();
        if direction != "whole" {
            input["role_id"] = json!(format!("review:{direction}"));
        }
        let attempt=self.update(|db| {
            ensure!(db.run_is_current(task,self.id)?,StaleTask(task.id.clone()));
            db.event("development_review_started",json!({"key":key,"direction":direction,"question":context["review_question"],
                "head":head,"evidence_digest":context["evidence_digest"],"scope":context["untrusted_evidence_request"],
                "independence":"fresh_session","goals":context["acceptance_items"],
                "review_obligation":context["review_obligation"]}),Some(task),Some(self.id))
        })?;
        let (report, sections) = if let Some(parts) = parts {
            self.review_parts(tree, &input, parts)?
        } else {
            (
                self.ask(tree, patch(&input, json!({"untrusted_diff":change})))?,
                vec![],
            )
        };
        frozen(tree, head)?;
        let verdict = string(&report.result, "status")?;
        ensure!(
            matches!(verdict, "approve" | "reject"),
            "Missing development review verdict."
        );
        let mut receipt = patch(&report.result, report.receipt());
        receipt = patch(
            &receipt,
            json!({"key":key,"attempt_event":attempt,"direction":context["review_direction"],"question":context["review_question"],
            "head":head,"base":context["base"],"policy":self.rt.settings.policy,"revision":task.revision,
            "verdict":verdict,"sections":sections,"evidence_digest":context["evidence_digest"],"test_risks":context["test_risks"],
            "scope":context["untrusted_evidence_request"],"goals":context["acceptance_items"],
            "review_obligation":context["review_obligation"]}),
        );
        if receipt["acceptance"].is_array() {
            receipt["acceptance_digest"] = json!(digest(&task.data["acceptance_items"]));
        }
        self.update(|db| {
            ensure!(
                db.run_is_current(task, self.id)?
                    && evidence_matches(db, &db.get(&task.id)?, context)?,
                "Development review inputs changed during judgment."
            );
            let fresh: bool = db.scalar(
                "SELECT count(*)=1 FROM events WHERE task_id=? AND kind='pi_session'
                 AND json_extract(data,'$.session_id')=?",
                [&task.id, &report.session],
            )?;
            ensure!(
                fresh && !report.session.is_empty(),
                "Development review requires a fresh independent session."
            );
            db.event(
                "development_review_direction",
                receipt.clone(),
                Some(task),
                Some(self.id),
            )?;
            Ok(())
        })?;
        Ok(receipt)
    }

    pub(in crate::engine) fn review_round(
        &self,
        tree: &Path,
        mut context: Value,
        change: &str,
        parts: Option<&[review::Part<'_>]>,
        paths: &[String],
    ) -> Result<Round> {
        let task = self.task;
        let (count, reasons) = plan(task, paths);
        let assigned = questions(task, count);
        if count > assigned.len() {
            return Ok(Round::Pause(format!(
                "{count} independent judgments requested. Only {} distinct review questions are configured. Remaining coverage is unresolved.",
                assigned.len()
            )));
        }
        let complex = count > 1;
        let Some((inputs, key)) = self.rt.store.read(|db| {
            let previous = db.event_bodies(&task.id, None, "review_rejected", 1)?.pop();
            let inputs = review_inputs(db, task)?;
            if previous.is_some_and(|event| event["review"]["inputs"] == inputs) {
                return Ok(None);
            }
            let key = evidence_key(db, task, &inputs)?;
            Ok(Some((inputs, key)))
        })?
        else {
            return Ok(Round::Pause("This candidate was already returned with the same evidence. Resolve the open findings, supply new evidence or clarify the requirement before repeating review.".into()));
        };
        context["evidence_digest"] = json!(key);
        context["complex_review"] = json!(complex);
        context["risk_reasons"] = json!(reasons);
        context["accepted_changes"] = accepted_changes(task);
        context["acceptance_items"] = task.data["acceptance_items"].clone();
        if complex {
            context["acceptance_items"] = goals(task, true);
            context["review_criteria"] = context["acceptance_items"].clone();
            context["structured_review"] = json!(true);
        }
        let mut directions = Vec::new();
        let mut requests = BTreeMap::new();
        let risk = coverage::classify(task);
        for (index, (direction, question)) in assigned.into_iter().enumerate() {
            let mut input = context.clone();
            input["review_direction"] = json!(direction);
            let obligation = risk.assignment(index);
            if obligation.is_object() {
                input["review_obligation"] = obligation;
                input["review_question"] = json!(format!(
                    "{question} Independently check the specific subject in review_obligation. Include a concrete failure case and supporting evidence for it in your assessment. Check the whole candidate as well."
                ));
            } else if complex {
                input["review_question"] = json!(question);
            }
            let receipt = self.direction(tree, &input, change, parts)?;
            for request in array_items(&receipt["evidence_requests"]) {
                let question = string(request, "question")?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                requests
                    .entry((request["goal_id"].as_u64(), question))
                    .or_insert_with(|| {
                        patch(request, json!({"parent_session":receipt["session"]}))
                    });
            }
            directions.push(receipt);
        }
        for request in requests.into_values() {
            let selected = array_items(&context["acceptance_items"])
                .filter(|goal| goal["id"] == request["goal_id"])
                .collect::<Vec<_>>();
            let input = patch(
                &context,
                json!({"review_direction":"supplement","untrusted_evidence_request":request,
                "acceptance_items":selected,"review_criteria":selected,
                "review_question":"Independently reproduce the assigned counterexample. Verify against the frozen source and current checks. Report the evidence and remaining gaps."}),
            );
            directions.push(self.direction(tree, &input, change, parts)?);
        }
        let history = self.rt.store.read(|db| pending(db, task, Some(&key)))?;
        let conflict = directions.iter().any(|r| r["verdict"] == "reject")
            && directions.iter().any(|r| r["verdict"] == "approve")
            || directions.iter().any(|row| {
                array_items(&row["acceptance"]).any(|a| {
                    directions.iter().any(|other| {
                        array_items(&other["acceptance"])
                            .any(|b| a["id"] == b["id"] && a["state"] != b["state"])
                    })
                })
            });
        let previous = history.iter().any(|issue| {
            !directions
                .iter()
                .any(|r| r["session"] == issue["session"] && issue["effective"].is_null())
        });
        if previous || conflict || directions.len() > count {
            let mut input = patch(
                &context,
                json!({"review_direction":"reconciliation","untrusted_review_findings":history,
                "untrusted_independent_reviews":directions,"review_question":"Recompute disputes from primary evidence. Resolve each preserved receipt exactly once using resolve_finding. Never count votes. A scope change requires a specific user decision. Check the whole candidate again."}),
            );
            if !complex {
                input["acceptance_items"] = goals(task, false);
            }
            directions.push(self.direction(tree, &input, change, parts)?);
        }
        let mut final_review = directions
            .iter()
            .rev()
            .find(|r| r["direction"] == "reconciliation" || r["verdict"] == "reject")
            .unwrap_or(&directions[0])
            .clone();
        final_review["binding"] = json!(binding(task)?);
        final_review["inputs"] = json!(inputs);
        final_review["accepted_changes"] = context["accepted_changes"].clone();
        final_review["required_directions"] = json!(count);
        final_review["risk_reasons"] = json!(reasons);
        final_review["history"] = json!(history);
        final_review["directions"] = json!(directions);
        final_review["open_findings"] = json!(self.rt.store.read(|db| pending(db, task, None))?);
        final_review["review_digest"] = json!(seal(&final_review));
        frozen(tree, string(&context, "candidate")?)?;
        Ok(Round::Complete(final_review))
    }
}

#[cfg(test)]
pub(crate) fn test_approval(db: &Db<'_>, task: &Task, review: &Value) -> Result<Value> {
    let inputs = review_inputs(db, task)?;
    let key = evidence_key(db, task, &inputs)?;
    let direction = patch(
        review,
        json!({"direction":"whole","session":"fixture-independent","evidence_digest":key}),
    );
    let mut review = patch(
        &direction,
        json!({"binding":binding(task)?,"inputs":inputs,
        "directions":[direction],"required_directions":1,"history":[],"open_findings":[]}),
    );
    review["review_digest"] = json!(seal(&review));
    Ok(review)
}

#[cfg(test)]
pub(crate) fn test_bound_approval(db: &Db<'_>, task: &Task) -> Result<Task> {
    let review = test_approval(db, task, &task.data["review"])?;
    db.patch_task(task,&task.phase,"candidate_approved",
        json!({"review":review,"development_review_version":1,"unresolved_items":[],"goal_coverage":coverage_rows(&review)}),
        json!({"review":review,"validation":task.data["validation"]}))
}

fn seal(review: &Value) -> String {
    digest(&json!([
        review["binding"],
        review["accepted_changes"],
        review["inputs"],
        review["evidence_digest"],
        review["required_directions"],
        review["directions"],
        review["history"],
        review["open_findings"],
        review["goals"],
        review["acceptance"],
        review["dispositions"],
        review["verdict"]
    ]))
}

pub(in crate::engine) fn approved(task: &Task, review: &Value) -> bool {
    let Ok(expected) = binding(task) else {
        return false;
    };
    let Some(count) = review["required_directions"]
        .as_u64()
        .map(|n| n as usize)
        .filter(|n| *n > 0)
    else {
        return false;
    };
    if review["binding"] != expected
        || review["review_digest"] != seal(review)
        || review["verdict"] != "approve"
        || (task.data["development_review_version"] == 1
            && &task.data["review"] == review
            && (task.data["goal_coverage"] != coverage_rows(review)
                || task.data["unresolved_items"] != review["open_findings"]))
    {
        return false;
    }
    let Some(rows) = review["directions"].as_array().filter(|r| r.len() >= count) else {
        return false;
    };
    let risk = coverage::classify(task);
    if count < risk.required_sessions {
        return false;
    }
    let assigned = questions(task, count);
    if assigned.len() != count {
        return false;
    }
    let mut sessions = BTreeSet::new();
    for (i, row) in rows.iter().enumerate() {
        if row["head"] != review["head"]
            || row["session"].as_str().is_none_or(str::is_empty)
            || !matches!(row["verdict"].as_str(), Some("approve" | "reject"))
            || row["evidence_digest"] != review["evidence_digest"]
            || !sessions.insert(row["session"].as_str())
        {
            return false;
        }
        if i < count
            && (row["direction"] != assigned[i].0 || row["review_obligation"] != risk.assignment(i))
        {
            return false;
        }
        if row["verdict"] == "approve"
            && (!test_risks::confirmed(row) || !review_covers_acceptance(task, row))
        {
            return false;
        }
        if row["verdict"] == "reject"
            && rows
                .last()
                .is_none_or(|r| r["direction"] != "reconciliation" || r["verdict"] != "approve")
        {
            return false;
        }
    }
    !array_items(&review["open_findings"])
        .any(|issue| issue["body"]["severity"] != "advisory" || issue["effective"] == false)
}

pub(in crate::engine) fn scope_question(task: &Task, review: &Value) -> Option<String> {
    let mut choices = BTreeSet::new();
    for item in array_items(&review["acceptance"]).filter(|row| row["state"] == "tradeoff_pending")
    {
        let goal = array_items(&review["goals"]).find(|g| g["id"] == item["id"]);
        choices.insert(format!(
            "{} — {}",
            goal.and_then(|g| g["text"].as_str())
                .unwrap_or("Original requirement"),
            item["summary"].as_str()?
        ));
    }
    for item in array_items(&review["dispositions"]).filter(|row| row["outcome"] == "needs_user") {
        choices.insert(item["evidence"].as_str()?.to_owned());
    }
    if choices.is_empty() {
        return None;
    }
    let question = format!(
        "Which scope should be verified for candidate {}?\n{}",
        review["head"].as_str()?,
        choices.into_iter().collect::<Vec<_>>().join("\n")
    );
    if array_items(&task.decision_context()["decisions"]).any(|d| d["question"] == question) {
        return None;
    }
    Some(question)
}

// The operator's option B applies to this list alone. Never treat free text,
// archival approval, or a decision on another commit as a waiver.
pub(in crate::engine) fn scope_request(review: &Value) -> Value {
    let mut receipts = json!({});
    for item in array_items(&review["open_findings"]) {
        let body = &item["body"];
        if body["state"] != "tradeoff_pending" || item["head"] != review["head"] {
            continue;
        }
        let Some(goal) = array_items(&review["goals"]).find(|g| g["id"] == body["goal_id"]) else {
            continue;
        };
        if !array_items(&review["acceptance"]).any(|a| {
            a["id"] == goal["id"]
                && a["state"] == "tradeoff_pending"
                && a["summary"] == body["summary"]
        }) {
            continue;
        }
        if let Some(id) = item["receipt_id"].as_str() {
            receipts[id] =
                json!({"goal_id":goal["id"],"original":goal["text"],"change":body["summary"]});
        }
    }
    json!({"head":review["head"],"receipts":receipts})
}

fn accepted_changes(task: &Task) -> Value {
    let mut result = json!({});
    for choice in array_items(&task.decision_context()["decisions"]).filter(|c| c["choice"] == "B")
    {
        let Some(id) = choice["id"].as_str() else {
            continue;
        };
        let request = &task.data["development_scope_requests"][id];
        if request["head"] != task.data["candidate"] {
            continue;
        }
        for (receipt, entry) in request["receipts"].as_object().into_iter().flatten() {
            result[receipt] = patch(entry, json!({"decision_id":id}));
        }
    }
    result
}

pub(in crate::engine) fn coverage_rows(review: &Value) -> Value {
    let rows = array_items(&review["goals"]).map(|goal| {
        let verdict = array_items(&review["acceptance"]).find(|item|item["id"]==goal["id"]).unwrap_or(&Value::Null);
        let change = array_items(&review["dispositions"])
            .filter(|d|d["outcome"]=="accepted_change")
            .filter_map(|d|d["receipt_id"].as_str())
            .map(|id| &review["accepted_changes"][id])
            .find(|change|change["goal_id"]==goal["id"] && change["original"]==goal["text"]);
        let state=match verdict["state"].as_str(){
            Some("verified") if change.is_some() => "accepted_change",
            Some("verified")=>"met",
            Some("partial")=>"partial",
            Some("tradeoff_pending")=>"tradeoff_pending",
            _=>"unmet"
        };
        patch(goal,json!({"status":state,"owner":review["session"],"counterexample":verdict["counterexample"],
            "delivery":verdict["delivery"],"evidence":verdict["evidence"],"summary":verdict["summary"],"scope_change":change}))
    });
    Value::Array(rows.collect())
}
