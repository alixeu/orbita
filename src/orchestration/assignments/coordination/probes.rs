//! Delivery receipts tell the manager which requests reached a completed turn.
#[cfg(test)]
mod tests;

use serde_json::Value;

pub(super) fn requested(message: &Value) -> bool {
    message["delivery"] == "auto"
        && matches!(
            message["intent"].as_str(),
            Some("question" | "request_review" | "request_update")
        )
}
