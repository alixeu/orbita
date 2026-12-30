//! Only host-recorded Pi launches bind a conversation to a scheduler handle.
//! Resolve handles inside the existing task/plan checks, never by session file.
use super::*;
use rusqlite::{OptionalExtension, params};

// A task's planner may start before its mailbox root exists. Other processes
// (e.g. native search) without an assignment are not planner sessions.
fn binding(db: &Db<'_>, task: &Task, session: &str) -> Result<Option<String>> {
    let launches = db.rows(
        "SELECT DISTINCT data->>'orch_node_id',data->>'assignment_generation',
            data->>'version',CASE WHEN data->>'orch_node_id' IS NULL THEN
            coalesce(data->>'phase' IN ('plan','implement','brainstorm_overall','brainstorm_synthesize'),0) ELSE 1 END
         FROM events WHERE task_id=?1 AND revision=?2 AND kind='pi_session' AND data->>'session_id'=?3",
        params![task.id,task.revision,session],
        |r| Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<u64>>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,bool>(3)?)),
    )?;
    if launches.is_empty() {
        return Ok(None);
    }
    let [(node, generation, version, true)] = launches.as_slice() else {
        bail!("Ambiguous or inaccessible workflow session.");
    };
    let plan = dag::plan_version(task);
    ensure!(
        version.is_none_or(|v| v == plan),
        "Superseded workflow session."
    );
    let Some(id) = node else {
        ensure!(generation.is_none(), "Missing assignment thread.");
        return Ok(Some(task.id.clone()));
    };
    let node = dag::get_node(db, id)?;
    ensure!(
        node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == plan
            && node.work_state != WorkState::Cancelled
            && (*generation == Some(node.generation)
                || generation.is_none() && node.parent_id.is_none()),
        "Superseded workflow session."
    );
    Ok(Some(if node.parent_id.is_none() {
        task.id.clone()
    } else {
        node.node_id
    }))
}

pub(crate) fn latest(db: &Db<'_>, task: &Task, node: Option<&WorkNode>) -> Result<Option<String>> {
    if node.is_some_and(|n| n.work_state == WorkState::Cancelled) {
        return Ok(None);
    }
    let session = db.scalar::<String>(
        "SELECT data->>'session_id' FROM events WHERE task_id=?1 AND revision=?2 AND kind='pi_session'
         AND json_type(data,'$.session_id')='text' AND length(trim(data->>'session_id'))>0
         AND (data->>'version' IS NULL OR data->>'version'=?3)
         AND ((data->>'orch_node_id'=?4 AND (data->>'assignment_generation'=?5 OR (?6 AND data->>'assignment_generation' IS NULL)))
           OR (?6 AND data->>'orch_node_id' IS NULL AND data->>'assignment_generation' IS NULL
               AND data->>'phase' IN ('plan','implement','brainstorm_overall','brainstorm_synthesize')))
         ORDER BY id DESC LIMIT 1",
        params![task.id,task.revision,dag::plan_version(task),node.map(|n|&n.node_id),node.map(|n|n.generation),node.is_none_or(|n|n.parent_id.is_none())],
    ).optional()?;

    Ok(session)
}

pub(super) fn sent_by(
    db: &Db<'_>,
    task: &Task,
    node: &WorkNode,
    event: i64,
) -> Result<Option<String>> {
    let Some(id) = db
        .scalar::<String>(
            "SELECT data->>'session_id' FROM events WHERE id=?1 AND task_id=?2 AND revision=?3
         AND kind='orch_message_sent' AND data->>'sender_id'=?4 AND data->>'sender_generation'=?5
         AND data->>'version'=?6 AND json_type(data,'$.session_id')='text'
         AND length(trim(data->>'session_id'))>0 AND EXISTS (
            SELECT 1 FROM events launch WHERE launch.task_id=?2 AND launch.revision=?3
            AND launch.kind='pi_session' AND launch.id<?1
            AND launch.data->>'session_id'=events.data->>'session_id')",
            params![
                event,
                task.id,
                task.revision,
                node.node_id,
                node.generation,
                node.plan_version
            ],
        )
        .optional()?
    else {
        return Ok(None);
    };
    let expected = if node.parent_id.is_none() {
        &task.id
    } else {
        &node.node_id
    };
    Ok((handle(db, task, &id, true)?.as_ref() == Some(expected)).then_some(id))
}

#[test]
fn original_sender_is_bound_before_send_and_never_becomes_a_live_reply_route() -> Result<()> {
    use crate::{
        orchestration::model::{Domain, NodePolicy},
        store::TaskMode,
        workflow::builtin,
    };
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    rt.store.write(|db| {
        let snapshot = builtin(TaskMode::Brainstorming)?;
        let task = db.add_local_mode(&crate::brainstorming::spec_from_text("Trace sources")?,json!({"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]}),TaskMode::Brainstorming)?;
        let root = dag::ensure_root_node(db, &task, dag::plan_version(&task), Domain::Research, "Lead", "Trace sources", NodePolicy::default(), None)?;
        let launch = |id| db.event("pi_session", json!({"session_id":id,"phase":"brainstorm_overall"}), Some(&task), None);
        let send = || db.event("orch_message_sent", json!({"session_id":"original","sender_id":root.node_id,"sender_generation":root.generation,"version":root.plan_version}), Some(&task), None);
        let unmatched = send()?;
        launch("original")?;
        let receipt = send()?;
        launch("replacement")?;
        assert_eq!(sent_by(db, &task, &root, unmatched)?, None);
        assert_eq!(sent_by(db, &task, &root, receipt)?.as_deref(), Some("original"));
        assert!(handle(db, &task, "original", false).is_err());
        assert_eq!(thread(db, &task, &root)?, "replacement");
        Ok(())
    })
}

fn reserved(db: &Db<'_>, task: &Task, id: &str) -> Result<bool> {
    Ok(matches!(id, "root" | "parent")
        || id == task.id
        || task
            .data
            .get("workflow_source_thread")
            .is_some_and(|v| v == id)
        || dag::resolve_node(
            db,
            &task.id,
            task.revision,
            dag::plan_version(task),
            None,
            id,
        )?
        .is_some())
}

// A duplicate endpoint could redirect a mailbox edge or create a cycle in the desktop tree.
pub(crate) fn unique(rows: &[Value], key: &str) -> Result<()> {
    let mut ids = std::collections::HashSet::new();
    for row in rows {
        ensure!(ids.insert(string(row, key)?), "Ambiguous workflow session.");
    }
    Ok(())
}

pub(crate) fn thread(db: &Db<'_>, task: &Task, node: &WorkNode) -> Result<String> {
    Ok(latest(db, task, Some(node))?.unwrap_or_else(|| node.node_id.clone()))
}

// Return a scheduler handle only for a session. Existing task, node and role
// references continue through the same authorization and routing as before.
pub(super) fn handle(
    db: &Db<'_>,
    task: &Task,
    id: &str,
    historical: bool,
) -> Result<Option<String>> {
    let mut found = None;
    let family = development::family(db, task)?;
    let members = if family.is_empty() {
        std::slice::from_ref(task)
    } else {
        &family
    };
    for member in members {
        let Some(handle) = binding(db, member, id)? else {
            continue;
        };
        ensure!(
            found.is_none() && !members.iter().any(|t| t.id == id) && !reserved(db, task, id)?,
            "Ambiguous workflow session."
        );
        if member.id != task.id && handle != member.id {
            ensure!(
                development::link(db, task)?
                    .is_some_and(|l| l.owner.id == member.id && l.requester.node_id == handle),
                "Inaccessible workflow session."
            );
        }
        if !historical {
            let node = if handle == member.id {
                development::registered_root(db, member)?
            } else {
                Some(dag::get_node(db, &handle)?)
            };
            ensure!(
                latest(db, member, node.as_ref())?.as_deref() == Some(id),
                "Superseded workflow session."
            );
        }
        found = Some(handle);
    }
    Ok(found)
}
