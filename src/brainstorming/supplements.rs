//! One trackable follow-up for a review gap. The author cannot sign it,
//! and a repeated or cyclic question is not counted as a new investigation.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::orchestration::{
    dag::{self, MAX_REVIEW_DEPTH},
    model::WorkState,
    records::{self, RecordKind},
};
use crate::store::{Db, Task};

pub(crate) fn investigate(
    rt: &crate::Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    question: &str,
    node_id: &str,
) -> Result<Value> {
    let generation = rt.store.write(|db| {
        records::ensure_current(db, task, run)?;
        let node = dag::get_node(db, node_id)?;
        ensure!(
            node.root_task_id == task.id
                && node.plan_version == dag::plan_version(task)
                && node.policy.independent
                && node.brief == question
                && node.work_state != WorkState::Cancelled,
            "The independent question or assignment changed."
        );
        if node.work_state == WorkState::Pending {
            dag::transition_state(
                db,
                task,
                Some(run),
                node_id,
                WorkState::Working,
                "investigation_started",
            )?;
        }
        Ok(node.generation)
    })?;
    let assignment = json!({"title":"Supplement","detail":question,"independent":true,"assignment_generation":generation});
    let mut input = json!({
        "purpose":"independent",
        "assignment":assignment,
        "policy_digest":crate::settings::digest(&assignment),
        "untrusted_material":[],
        "role_model":"default",
        "base":context["base"],
        "version":context["version"],
        "role_id":format!("analyst-supplement-{node_id}"),
        "orch_node_id":node_id,
        "scheduler_purpose":"research.assigned",
        "assignment_key":format!("supplement:{node_id}")
    });
    // An independent check has no inherited role, prompt or parent material.
    crate::orchestration::delegation::configure_workflow(task, &mut input)?;
    let report = crate::orchestration::assignments::saved_contribution(
        rt,
        task,
        run,
        &rt.root,
        "research_analyze",
        "Supplement",
        &input,
    )?;
    Ok(report.result)
}

pub(crate) fn active(data: &Value) -> Option<Value> {
    data["brainstorm_supplement"]
        .as_object()
        .filter(|row| row.get("status").and_then(Value::as_str) == Some("open"))
        .map(|_| data["brainstorm_supplement"].clone())
}

pub(crate) fn open(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    parent_id: Option<&str>,
    question: &str,
    author_session: Option<&str>,
    data: &mut Value,
) -> Result<Value> {
    let question = question.trim();
    ensure!(!question.is_empty(), "A supplement needs one question.");
    let normalized = crate::orchestration::research::probe_key(question);
    let candidate_id = data["work_state"]["candidate_id"].clone();
    if let Some(existing) = crate::array_items(&data["brainstorm_supplements"]).find(|row| {
        row["candidate_id"] == candidate_id
            && row["status"] == "answered"
            && row["question"]
                .as_str()
                .is_some_and(|prior| crate::orchestration::research::probe_key(prior) == normalized)
    }) {
        let mut reused = existing.clone();
        reused["reused"] = json!(true);
        return Ok(reused);
    }
    let key = format!(
        "followup-{}",
        &records::canonical_digest(&json!([
            data["work_state"]["candidate_id"],
            parent_id.unwrap_or("root"),
            question
        ]))[..16]
    );
    if let Some(existing) = dag::find_research_node(db, task, &key)? {
        let row = json!({
            "status": if existing.work_state == WorkState::Completed { "answered" } else { "open" },
            "question": question,
            "node_id": existing.node_id,
            "node_key": key,
            "depth": existing.depth,
            "parent_id": parent_id,
            "author_session": author_session,
            "reused": true
        });
        if row["status"] == "open" {
            data["brainstorm_supplement"] = row.clone();
        }
        return Ok(row);
    }
    let node =
        dag::open_independent_follow_up(db, task, run, parent_id, &key, "Supplement", question)?;
    ensure!(
        node.depth <= MAX_REVIEW_DEPTH,
        "Supplement depth {} exceeds D{MAX_REVIEW_DEPTH}.",
        node.depth
    );
    let row = json!({
        "status": "open",
        "candidate_id":candidate_id,
        "question": question,
        "node_id": node.node_id,
        "node_key": key,
        "depth": node.depth,
        "parent_id": parent_id,
        "author_session": author_session,
        "reused": false
    });
    data["brainstorm_supplement"] = row.clone();
    if !data["brainstorm_supplements"].is_array() {
        data["brainstorm_supplements"] = json!([]);
    }
    let history = data["brainstorm_supplements"]
        .as_array_mut()
        .expect("history");
    if !history.iter().any(|item| item["node_id"] == node.node_id) {
        history.push(row.clone());
    }
    Ok(row)
}

/// Record the investigation. A matching author session leaves the node open.
pub(crate) fn settle_answer(
    db: &Db<'_>,
    task: &Task,
    _run: &str,
    answer: &Value,
    investigator_session: Option<&str>,
    scope: &records::Scope,
    data: &mut Value,
) -> Result<()> {
    let supplement = active(data).context("No open supplement.")?;
    let author = supplement["author_session"].as_str();
    ensure!(
        investigator_session.is_some() && investigator_session != author,
        "The author cannot sign this independent follow-up."
    );
    let node_id = supplement["node_id"]
        .as_str()
        .context("Missing follow-up node.")?;
    let id = crate::string(answer, "submission_id")?;
    let report =
        records::get_in_scope(db, scope, id)?.context("Missing supplemental submission.")?;
    let node = dag::get_node(db, node_id)?;
    ensure!(
        node.root_task_id == task.id
            && node.work_state == WorkState::Completed
            && report.kind == RecordKind::Submission
            && report.node_id.as_deref() == Some(node_id)
            && report.generation == Some(node.generation as i64)
            && report.session_id.as_deref() == investigator_session
            && report.body["status"] == "deliver"
            && report.body["independent"] == true
            && report.body["report"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty()),
        "The investigation requires a committed independent submission."
    );
    let summary = crate::string(&report.body, "summary")?;
    data["brainstorm_supplement"]["submission_id"] = json!(id);
    data["brainstorm_supplement"]["status"] = json!("answered");
    data["brainstorm_supplement"]["answer"] = json!(summary);
    if let Some(history) = data["brainstorm_supplements"].as_array_mut()
        && let Some(item) = history.iter_mut().find(|item| item["node_id"] == node_id)
    {
        item["status"] = json!("answered");
        item["submission_id"] = json!(id);
        item["answer"] = json!(summary);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestration::workflow::State;

    #[test]
    fn supplement_uses_a_real_invocation_and_reuses_the_committed_answer() -> Result<()> {
        let (_dir, rt, task, run, ctx) =
            super::super::research_tests::research_runtime(10, "standard")?;
        let mut data = task.data.clone();
        let question = "What changes if the official close is missing?";
        let open = rt.store.write(|db| {
            open(
                db,
                &task,
                Some(&run),
                None,
                question,
                Some("writer"),
                &mut data,
            )
        })?;
        let id = open["node_id"].as_str().unwrap();
        let answer = investigate(&rt, &task, &run, &ctx, question, id)?;
        assert_eq!(answer, investigate(&rt, &task, &run, &ctx, question, id)?);
        rt.store.write(|db| {
            let scope = State::load(&task.data)?.scope(&task)?;
            assert_eq!(records::list(db, &scope, RecordKind::Invocation)?.len(), 1);
            let reports = records::list(db, &scope, RecordKind::Submission)?;
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0].body["independent"], true);
            assert_eq!(reports[0].id, answer["submission_id"]);
            settle_answer(
                db,
                &task,
                &run,
                &answer,
                reports[0].session_id.as_deref(),
                &scope,
                &mut data,
            )?;
            assert!(active(&data).is_none());
            let repeated = super::open(
                db,
                &task,
                Some(&run),
                Some(id),
                question,
                Some("writer"),
                &mut data,
            )?;
            assert_eq!(repeated["reused"], true);
            assert_eq!(repeated["submission_id"], answer["submission_id"]);
            Ok(())
        })
    }

    #[test]
    fn supplements_nest_to_d3_reuse_the_same_question_and_reject_a_cycle() -> Result<()> {
        let (_dir, rt, task, run, ctx) =
            super::super::research_tests::research_runtime(10, "standard")?;
        let mut data = task.data.clone();
        let third = rt.store.write(|db| {
            let first = open(
                db,
                &task,
                None,
                None,
                "Who prices a missing close?",
                Some("author"),
                &mut data,
            )?;
            assert_eq!(first["depth"], 1);
            let again = open(
                db,
                &task,
                None,
                None,
                "Who prices a missing close?",
                Some("author"),
                &mut data,
            )?;
            assert_eq!(again["node_id"], first["node_id"]);
            assert_eq!(again["reused"], true);
            let second = open(
                db,
                &task,
                None,
                first["node_id"].as_str(),
                "Which timestamp is valid?",
                Some("author"),
                &mut data,
            )?;
            assert_eq!(second["depth"], 2);
            let third = open(
                db,
                &task,
                None,
                second["node_id"].as_str(),
                "What is the fallback price?",
                Some("author"),
                &mut data,
            )?;
            assert_eq!(third["depth"], 3);
            let refused = open(
                db,
                &task,
                None,
                third["node_id"].as_str(),
                "Is there another feed?",
                Some("author"),
                &mut data,
            );
            assert!(refused.unwrap_err().to_string().contains("D3"));
            let cycle = open(
                db,
                &task,
                None,
                second["node_id"].as_str(),
                "Who prices a missing close?",
                Some("author"),
                &mut data,
            );
            assert!(cycle.unwrap_err().to_string().contains("Cyclic"));
            let scope = State::load(&task.data)?.scope(&task)?;
            let err = settle_answer(
                db,
                &task,
                "run",
                &json!({"summary":"Author answered."}),
                Some("author"),
                &scope,
                &mut data,
            );
            assert!(err.unwrap_err().to_string().contains("author"));
            assert_eq!(data["brainstorm_supplement"]["status"], "open");
            Ok(third)
        })?;
        let answer = investigate(
            &rt,
            &task,
            &run,
            &ctx,
            "What is the fallback price?",
            crate::string(&third, "node_id")?,
        )?;
        rt.store.write(|db| {
            let scope = State::load(&task.data)?.scope(&task)?;
            let report =
                records::get_in_scope(db, &scope, crate::string(&answer, "submission_id")?)?
                    .context("Missing nested submission.")?;
            settle_answer(
                db,
                &task,
                &run,
                &answer,
                report.session_id.as_deref(),
                &scope,
                &mut data,
            )?;
            assert_eq!(data["brainstorm_supplement"]["status"], "answered");
            let node = dag::get_node(db, third["node_id"].as_str().unwrap())?;
            assert_eq!(
                node.work_state,
                crate::orchestration::model::WorkState::Completed
            );
            Ok(())
        })
    }
}
