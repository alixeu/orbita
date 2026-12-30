//! Bind human approval to the exact current delivery. Historical exports keep
//! their original receipt, but cannot authorize a new workflow.
use super::*;

pub(crate) fn approved(db: &Db<'_>, topic: &Task) -> Result<Value> {
    authorize(topic, &local_actor()?)?;
    let requested = version(topic)?;
    let source = db.brainstorm_approved_version(topic, requested)?;
    review::require_current_evidence(db, &source)?;
    let data = &source.data;
    let scope = scope_of(&source)?;
    let id = string(&data["work_state"], "candidate_id")?;
    let receipt = records::list(db, &scope, records::RecordKind::Delivery)?
        .into_iter()
        .find(|r| {
            r.candidate_id.as_deref() == Some(id)
                && r.body["document_digest"] == data["brainstorm_digest"]
        })
        .context("Missing source delivery receipt.")?;
    Ok(json!({
        "task_id":source.id, "version":requested, "source_revision":source.revision,
        "candidate_id":id, "delivery_id":receipt.id,
        "evidence_digest":review::evidence_digest(db,&source)?,
        "digest":data["brainstorm_digest"], "documents":data["brainstorm_documents"],
        "decision":data["brainstorm_decision"], "base":data["research_base"],
    }))
}

/// Preserve the reviewed acceptance criteria across a change of workflow. A
/// document without engineering criteria needs the operator's explicit brief.
pub(crate) fn bind_scope(source: &Task, spec: &mut Value, design: &mut Value) -> Result<()> {
    spec["acceptance_criteria"] = match source.brainstorm_acceptance()? {
        Some(criteria) => json!(criteria),
        None => spec["objective"].clone(),
    };
    design["acceptance_items"] = numbered_acceptance(&spec["acceptance_criteria"])?;
    design["scope"] = json!({"objective":spec["objective"], "constraints":spec["constraints"]});
    Ok(())
}
