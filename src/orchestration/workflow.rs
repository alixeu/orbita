//! Durable coordination state shared by planning and document delivery.
use super::records::Scope;
use crate::store::Task;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) fn version(task: &Task) -> Result<i64> {
    data_version(&task.data)
}

pub(crate) fn data_version(data: &Value) -> Result<i64> {
    data["work_version"]
        .as_i64()
        .filter(|v| *v > 0)
        .context("Missing or invalid work version.")
}

crate::store::text_enum!(Step, "Unknown workflow step {:?}.", {
    Overall => "overall",
    Analyze => "analyze",
    Synthesize => "synthesize",
    Verify => "verify",
    Finalize => "finalize",
});

/// What the lead was asked to change, so an unchanged resubmission is detected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Awaiting {
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub step: Step,
    pub epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<Awaiting>,
    pub stalled: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl State {
    pub fn initial() -> Self {
        Self {
            step: Step::Overall,
            epoch: 1,
            candidate_id: None,
            awaiting: None,
            stalled: 0,
            last_error: None,
        }
    }

    pub fn load(data: &Value) -> Result<Self> {
        let state: Self = serde_json::from_value(
            data.get("work_state")
                .context("Missing work state.")?
                .clone(),
        )?;
        ensure!(state.epoch > 0, "Invalid work epoch.");
        Ok(state)
    }
    pub fn store_into(&self, data: &mut Value) {
        data["work_state"] = serde_json::to_value(self).expect("serializing work state");
    }
    pub fn scope(&self, task: &Task) -> Result<Scope> {
        Ok(Scope::new(
            &task.id,
            task.revision,
            version(task)?,
            self.epoch,
        ))
    }
}
pub(crate) fn current_step(data: &Value) -> Option<&str> {
    data["work_state"]["step"].as_str()
}

#[cfg(test)]
#[test]
fn missing_state_is_not_a_new_run() {
    use serde_json::json;
    for data in [
        json!({}),
        json!({"work_state":null}),
        json!({"work_state":{"step":"overall","epoch":0,"stalled":0}}),
        json!({"work_state":{"step":"overall","epoch":1}}),
    ] {
        assert!(State::load(&data).is_err());
    }
}
