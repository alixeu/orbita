//! Retry backoff schedule, failure classification, and safe error formatting
//! for GitHub editor jobs.

use crate::redact;

pub(crate) const MAX_ATTEMPTS: i64 = 6;
const MAX_ERROR_CHARS: usize = 1_500;

/// Compute bounded exponential backoff delay in seconds for a failed attempt count:
/// 15s, 30s, 60s, 120s, 300s, 600s.
pub(crate) fn retry_delay_secs(attempts: i64) -> i64 {
    match attempts {
        ..=1 => 15,
        2 => 30,
        3 => 60,
        4 => 120,
        5 => 300,
        _ => 600,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FailureDisposition {
    Retry { next_retry_at: i64, error: String },
    Permanent { error: String },
}

/// Redact secrets and truncate an error chain to at most 1500 characters.
pub(crate) fn format_safe_error(error: &anyhow::Error) -> String {
    let redacted = redact(&format!("{error:#}"));
    if redacted.chars().count() <= MAX_ERROR_CHARS {
        return redacted;
    }
    let prefix: String = redacted.chars().take(MAX_ERROR_CHARS - 3).collect();
    format!("{prefix}...")
}

fn is_permanent_message(lower: &str) -> bool {
    const PERMANENT_MARKERS: &[&str] = &[
        "redaction check failed",
        "unredacted secret",
        "contains a secret",
        "invalid config",
        "missing config",
        "not configured",
        "github editor is disabled",
        "unauthorized",
        "forbidden",
        "bad credentials",
        "invalid token",
        "permission denied",
        "stale",
        "superseded",
        "version mismatch",
        "digest mismatch",
        "source_digest",
        "task cancelled",
        "task is cancelled",
        "invalid submission",
        "invalid asset",
        "duplicate asset",
        "validation failed",
        "category id",
        "repository mismatch",
        "does not match expected repository",
        "permanent failure",
    ];
    PERMANENT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Classify an editor error into a retryable backoff or a permanent failure.
pub(crate) fn classify_failure(
    error: &anyhow::Error,
    attempts: i64,
    now_ts: i64,
) -> FailureDisposition {
    let safe_error = format_safe_error(error);
    if attempts >= MAX_ATTEMPTS {
        return FailureDisposition::Permanent { error: safe_error };
    }
    let lower = safe_error.to_ascii_lowercase();
    if is_permanent_message(&lower) {
        return FailureDisposition::Permanent { error: safe_error };
    }
    let delay = retry_delay_secs(attempts.max(1));
    FailureDisposition::Retry {
        next_retry_at: now_ts.saturating_add(delay),
        error: safe_error,
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    #[test]
    fn classifies_permanent_errors_and_max_attempts() {
        let now = 1_000;
        for msg in [
            "Redaction check failed: body contains an unredacted secret or token.",
            "Invalid config: missing discussions category id",
            "Stale submission version 1: expected version 2.",
            "Task superseded by newer generation.",
            "Unauthorized: bad credentials",
            "Repository mismatch detected.",
        ] {
            let err = anyhow!(msg);
            match classify_failure(&err, 1, now) {
                FailureDisposition::Permanent { error } => assert!(!error.is_empty()),
                FailureDisposition::Retry { .. } => panic!("expected permanent for: {msg}"),
            }
        }

        // Transient error becomes permanent once attempts reach MAX_ATTEMPTS.
        let transient = anyhow!("HTTP 503 service unavailable");
        assert!(matches!(
            classify_failure(&transient, MAX_ATTEMPTS, now),
            FailureDisposition::Permanent { .. }
        ));
    }

    #[test]
    fn classifies_transient_errors_as_retry_with_backoff() {
        let now = 2_000;
        for msg in [
            "Network timeout while calling GitHub GraphQL API",
            "HTTP 429 secondary rate limit exceeded",
            "Model response truncated unexpectedly",
            "Connection reset by peer",
        ] {
            let err = anyhow!(msg);
            match classify_failure(&err, 3, now) {
                FailureDisposition::Retry {
                    next_retry_at,
                    error,
                } => {
                    assert_eq!(next_retry_at, now + 60);
                    assert!(!error.is_empty());
                }
                FailureDisposition::Permanent { .. } => panic!("expected retry for: {msg}"),
            }
        }
    }

    #[test]
    fn formats_safe_error_with_redaction_and_truncation() {
        let err = anyhow!(
            "Authorization: Bearer topsecret12345 {}",
            "中".repeat(2_000)
        );
        let safe = format_safe_error(&err);
        assert!(!safe.contains("topsecret12345"));
        assert!(safe.contains("[redacted]"));
        assert!(safe.chars().count() <= MAX_ERROR_CHARS);
        assert!(safe.ends_with("..."));
    }
}
