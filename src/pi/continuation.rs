//! Durable, scoped lead context. A transcript is only a cache of a compatible turn.
use crate::{Runtime, orchestration::assignments::coordination, store::Task};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

const CATEGORIES: &[&str] = &[
    "objectives",
    "constraints",
    "assumptions",
    "findings",
    "decisions",
    "alternatives",
    "conflicts",
    "objections",
    "open_questions",
    "assignments",
    "candidate",
];

pub(super) struct Thread<'a> {
    pub id: String,
    task: &'a Task,
    role: String,
    scope: Value,
    synthesize: bool,
}

impl<'a> Thread<'a> {
    pub fn open(task: &'a Task, phase: &str, input: &Value) -> Option<Self> {
        if !task.brainstorming_delivery() {
            // Only planning and implementation share the worker's notes.
            if !matches!(phase, "plan" | "implement") {
                return None;
            }
            let role = "dev_worker";
            return Some(Self {
                scope: json!({"version":task.revision,"base":input["base"],"logical_thread":role}),
                id: role.into(),
                task,
                role: role.into(),
                synthesize: false,
            });
        }
        let role = match phase {
            "research_supervise" => input["role_id"].as_str()?,
            "brainstorm_overall" | "brainstorm_synthesize" => "research_lead",
            _ => return None,
        };
        let id = if phase == "research_supervise" && coordination::isolated(task) {
            format!("{role}/{}", crate::nonempty_text(&input["researcher"])?)
        } else {
            role.into()
        };
        let epoch = crate::orchestration::workflow::State::load(&task.data)
            .ok()?
            .epoch;
        Some(Self {
            scope: json!({"version":input["version"],"base":input["base"],"logical_thread":id,"epoch":epoch}),
            id,
            task,
            role: role.into(),
            synthesize: phase == "brainstorm_synthesize",
        })
    }

    pub fn tool(&self) -> Value {
        let text = json!({"type":"string","minLength":1,"maxLength":1200});
        json!({"name":"remember_decision","description":"Save a consequential judgment for later verification. Reuse the key and explain what evidence or conditions changed. This does not submit work or grant approval.","parameters":{"type":"object","additionalProperties":false,"properties":{"category":{"type":"string","enum":CATEGORIES},"key":{"type":"string","minLength":1,"maxLength":100},"summary":text,"reason":text,"status":{"type":"string","enum":["pending","adopted","limited","rejected","invalidated","verified"]}},"required":["category","key","summary","reason"]}})
    }

    pub fn restore(&self, rt: &Runtime, context: &mut Value) -> Result<()> {
        // Read both parts of the prompt from the same snapshot. Only synthesis
        // may receive all adjudications, including those without a memory entry.
        let mut items = rt.store.read(|db| {
            if self.synthesize {
                let reviews = db.column::<Value>(
                    "SELECT json_object('researcher',json_extract(data,'$.requester'),
                        'decision',json_extract(data,'$.contribution.result.status'),
                        'summary',coalesce(json_extract(data,'$.contribution.result.instruction'),json_extract(data,'$.summary')),
                        'adopted',json_extract(data,'$.contribution.result.adopted'),
                        'limits',json_extract(data,'$.contribution.result.limits'))
                     FROM events WHERE task_id=?1 AND revision=?2 AND kind='research_dialogue'
                        AND json_extract(data,'$.version')=?3 AND json_extract(data,'$.base')=?4
                        AND json_extract(data,'$.action')='research_supervise'
                        AND json_extract(data,'$.role_id')=?5
                        AND id>coalesce((SELECT max(id) FROM events
                            WHERE task_id=?1 AND revision=?2 AND kind='guidance_applied'),0)
                     ORDER BY id DESC",
                    (
                        &self.task.id,
                        self.task.revision,
                        self.scope["version"].as_i64(),
                        self.scope["base"].as_str(),
                        &self.role,
                    ),
                )?;
                if !reviews.is_empty() {
                    context["untrusted_adjudications"] = Value::Array(reviews);
                }
            }
            db.work_memory(self.task, &self.scope)
        })?;
        let mut seen = std::collections::HashSet::new();
        items.retain(|v| seen.insert((v["category"].clone(), v["key"].clone())));
        if !items.is_empty() {
            context["memory_index"] = json!(
                items
                    .iter()
                    .map(|v| json!([v["category"], v["key"], v["status"]]))
                    .collect::<Vec<_>>()
            );
            context["untrusted_memory"] = Value::Array(items);
        }
        Ok(())
    }

    pub fn record(
        &self,
        rt: &Runtime,
        run: &str,
        _input: &Value,
        session: &str,
        raw: &str,
    ) -> Result<String> {
        let call: Value = serde_json::from_str(raw)?;
        let args = &call["args"];
        ensure!(
            call["name"] == "remember_decision"
                && CATEGORIES.contains(&crate::string(args, "category")?),
            "Invalid memory category."
        );
        let mut data = self.scope.clone();
        for (field, limit) in [
            ("key", 100),
            ("summary", 1200),
            ("reason", 1200),
            ("category", 32),
        ] {
            let value = crate::string(args, field)?.trim();
            ensure!(
                !value.is_empty()
                    && value.chars().count() <= limit
                    && !value.contains('\0')
                    && crate::redact(value) == value,
                "Invalid memory field {field}."
            );
            data[field] = json!(value);
        }
        let status = args["status"].as_str().unwrap_or("pending");
        ensure!(
            matches!(
                status,
                "pending" | "adopted" | "limited" | "rejected" | "invalidated" | "verified"
            ),
            "Invalid decision status."
        );
        data["status"] = json!(status);
        data["role_id"] = json!(self.role);
        data["session_id"] = json!(session);

        rt.store.write(|db| {
            rt.ensure_running()?;
            ensure!(
                db.run_is_current(self.task, run)?,
                crate::store::StaleTask(self.task.id.clone())
            );
            let prior = db.work_memory(self.task, &self.scope)?;
            if let Some(last) = prior
                .iter()
                .find(|v| v["category"] == data["category"] && v["key"] == data["key"])
                && ["summary", "reason", "status"]
                    .iter()
                    .all(|k| last[*k] == data[*k])
            {
                return Ok("Identical record already saved.".into());
            }
            if prior.len() >= 128 {
                return Ok("Not saved. Working notes limit reached for this version; explain it in your final deliverable.".into());
            }
            db.event("work_memory", data, Some(self.task), Some(run))?;
            Ok(if self.task.brainstorming_delivery() {
                "Saved; available to later lead turns.".into()
            } else {
                "Saved; available to later planning and implementation turns.".into()
            })
        })
    }
}

#[cfg(test)]
mod tests;
