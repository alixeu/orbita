//! Progress watchdog detecting repeated equivalent or mixed no-progress tool batches.
//!
//! Normalizes tool name, arguments, and result class while excluding IDs and wall time.
//! Counts progress on new authorized source spans, new committed material, validated edits
//! to the deliverable, resolved errors, or phase transitions.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::settings::digest;

pub(crate) const EQUIVALENT_STALL_LIMIT: usize = 3;
pub(crate) const MIXED_STALL_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StallAction {
    Continue,
    InjectRecovery,
    FreshResume,
    Block,
}

#[derive(Default)]
pub(super) struct ProgressWatchdog {
    last_batch_fp: Option<String>,
    consecutive_equivalent: usize,
    consecutive_mixed: usize,
    recovery_stage: u8,
    seen_progress_keys: BTreeSet<String>,
    pub last_trace: Vec<String>,
}

/// Produce a stable fingerprint for one tool call excluding volatile IDs/timestamps.
pub(crate) fn tool_fingerprint(
    tool_name: &str,
    args: &Value,
    is_error: bool,
    result_class: &str,
) -> String {
    let normalized_args = match tool_name {
        // Any echo/noop bash command collapses its text if it only outputs placeholder text;
        // genuine differing commands retain their normalized string.
        "bash" => {
            let cmd = args["command"].as_str().unwrap_or_default().trim();
            let collapsed = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed == "echo ."
                || collapsed == "true"
                || collapsed.starts_with("echo ") && result_class == "trivial"
            {
                Value::String("bash:noop".to_owned())
            } else {
                Value::String(collapsed)
            }
        }
        _ => args.clone(),
    };
    digest(&serde_json::json!([
        tool_name,
        normalized_args,
        is_error,
        result_class
    ]))
}

impl ProgressWatchdog {
    /// Observe one completed tool batch and decide whether execution is progressing,
    /// stalled (needing recovery injection), needs a single fresh minimal resume, or must block.
    ///
    /// `progress_keys` lists newly achieved progress facts in this batch (e.g. `"read:src1:1-50"`,
    /// `"write:proposal.md:<hash>"`, `"error_resolved:read"`, `"submitted:<id>"`).
    /// Rewriting todos or repeating identical outputs emits zero progress keys.
    pub(crate) fn observe_batch(
        &mut self,
        batch_fingerprints: &[String],
        progress_keys: &[String],
        trace_summary: String,
    ) -> StallAction {
        if batch_fingerprints.is_empty() {
            return StallAction::Continue;
        }
        let mut sorted = batch_fingerprints.to_vec();
        sorted.sort();
        let batch_fp = digest(&serde_json::json!(sorted));

        let mut made_progress = false;
        for key in progress_keys {
            if self.seen_progress_keys.insert(key.clone()) {
                made_progress = true;
            }
        }

        if self.last_trace.len() >= 12 {
            self.last_trace.remove(0);
        }
        self.last_trace.push(trace_summary);

        if made_progress {
            self.consecutive_equivalent = 0;
            self.consecutive_mixed = 0;
            self.last_batch_fp = Some(batch_fp);
            return StallAction::Continue;
        }

        if self.last_batch_fp.as_deref() == Some(batch_fp.as_str()) {
            self.consecutive_equivalent += 1;
        } else {
            self.consecutive_equivalent = 1;
            self.last_batch_fp = Some(batch_fp);
        }
        self.consecutive_mixed += 1;

        self.evaluate_threshold()
    }

    /// Provider loop stops enter the same recovery path immediately.
    pub(crate) fn observe_provider_loop(&mut self, detail: &str) -> StallAction {
        if self.last_trace.len() >= 12 {
            self.last_trace.remove(0);
        }
        self.last_trace
            .push(format!("provider_loop_stop: {detail}"));
        self.consecutive_equivalent = EQUIVALENT_STALL_LIMIT;
        self.evaluate_threshold()
    }

    fn evaluate_threshold(&mut self) -> StallAction {
        let stalled = self.consecutive_equivalent >= EQUIVALENT_STALL_LIMIT
            || self.consecutive_mixed >= MIXED_STALL_LIMIT;
        if !stalled {
            return StallAction::Continue;
        }
        self.consecutive_equivalent = 0;
        self.consecutive_mixed = 0;
        match self.recovery_stage {
            0 => {
                self.recovery_stage = 1;
                StallAction::InjectRecovery
            }
            1 => {
                self.recovery_stage = 2;
                StallAction::FreshResume
            }
            _ => {
                self.recovery_stage = 3;
                StallAction::Block
            }
        }
    }

    pub(crate) fn recovery_message(allowed_next: &[&str], reason: &str) -> String {
        let mut message = format!(
            "No progress detected ({reason}). Try another approach or explain the concrete blocker in your final reply."
        );
        if !allowed_next.is_empty() {
            message.push_str(&format!(
                " Available tools include {}.",
                allowed_next.join(", ")
            ));
        }
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watchdog_escalates_repeated_batches_and_recovers_immediately_on_provider_loops() {
        let mut wd = ProgressWatchdog::default();
        let fp = tool_fingerprint("bash", &json!({"command": "echo ."}), false, "trivial");
        for escalation in [
            StallAction::InjectRecovery,
            StallAction::FreshResume,
            StallAction::Block,
        ] {
            for expected in [StallAction::Continue, StallAction::Continue, escalation] {
                assert_eq!(
                    wd.observe_batch(std::slice::from_ref(&fp), &[], "echo .".into()),
                    expected
                );
            }
        }

        // Provider loop stop triggers immediately.
        let mut loop_wd = ProgressWatchdog::default();
        assert_eq!(
            loop_wd.observe_provider_loop("repeated 9x"),
            StallAction::InjectRecovery
        );
    }
}
