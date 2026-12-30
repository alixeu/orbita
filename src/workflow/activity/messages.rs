use super::*;

const MAX_MESSAGES: usize = 100;

impl Activity {
    // Keep both ID spaces distinct. The shared event sequence orders them, but
    // delivery belongs to the mailbox row or the recipient's prompt receipt.
    // CROSS JOIN keeps the small family on the outside of the indexed events
    // lookup, even when the latest messages all belong to another workflow.
    pub(super) fn messages(&self, db: &Db<'_>) -> Result<Vec<Value>> {
        db.rows(
            "WITH family AS MATERIALIZED (
                SELECT key task, value->>'id' id, value->>'revision' revision,
                    value->>'version' version, value->>'generation' generation FROM json_each(?1)
             ), nodes AS MATERIALIZED (
                SELECT key node, value->>'id' id, value->>'task' task, value->>'generation' generation FROM json_each(?2)
             ), observed AS MATERIALIZED (
                SELECT r.id recipient, a.data->>'message_id' message_id, max(a.id) receipt
                FROM family r CROSS JOIN events a ON a.task_id=r.task AND a.revision=r.revision
                WHERE a.kind='workflow_development_observed' AND length(a.data->>'session_id')>0
                GROUP BY r.id, a.data->>'message_id'
             ), recent AS (
                SELECT m.event_id seq, 'mailbox:' || m.id id, s.id sender, r.id recipient,
                    m.delivery_state status, m.body summary
                FROM family f JOIN work_messages m ON m.root_task_id=f.task
                    AND m.task_revision=f.revision AND m.plan_version=f.version
                JOIN nodes s ON s.task=f.task AND s.node=m.sender_id AND s.generation=m.sender_generation
                JOIN nodes r ON r.task=f.task AND r.node=m.recipient_id AND r.generation=m.recipient_generation
                WHERE m.delivery_state<>'superseded'
                UNION ALL
                SELECT e.id, 'event:' || e.id, coalesce(s.id,f.id), r.id,
                    CASE WHEN a.receipt>e.id THEN 'observed'
                        WHEN e.data->>'delivery_state'='recorded' THEN 'recorded' ELSE 'queued' END,
                    e.data->>'message'
                FROM family f CROSS JOIN events e ON e.task_id=f.task AND e.revision=f.revision AND e.kind='dev_finding'
                JOIN family r ON r.task=e.data->>'recipient' AND r.revision=e.data->>'recipient_revision'
                LEFT JOIN observed a ON a.recipient=r.id AND a.message_id=e.id
                LEFT JOIN nodes s ON s.task=f.task AND s.node=e.data->>'sender' AND s.generation=e.data->>'sender_generation'
                WHERE json_type(e.data,'$.message')='text' AND (s.id IS NOT NULL OR
                    (coalesce(e.data->>'sender',f.task)=f.task AND
                     (e.data->>'sender_generation' IS NULL OR e.data->>'sender_generation'=f.generation)))
                ORDER BY 1 DESC LIMIT ?3
             ) SELECT id,sender,recipient,status,summary FROM recent ORDER BY seq",
            params![serde_json::to_string(&self.tasks)?, serde_json::to_string(&self.nodes)?, MAX_MESSAGES],
            |row| Ok(json!({"id":row.get::<_,String>(0)?,"sender":row.get::<_,String>(1)?,
                "recipient":row.get::<_,String>(2)?,"status":row.get::<_,String>(3)?,
                "summary":preview(&row.get::<_,String>(4)?,320)})),
        )
    }
}
