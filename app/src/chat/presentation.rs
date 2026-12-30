use super::{Chat, Message};
use serde_json::Value;

const TOKEN_COUNTS: [(&str, &str); 5] = [
    ("input", "输入"),
    ("output", "输出"),
    ("cacheRead", "缓存读取"),
    ("cacheWrite", "缓存写入"),
    ("totalTokens", "合计"),
];

impl Chat {
    pub fn plan_progress(&self) -> Option<(usize, usize)> {
        let total = self.plan.len();
        (total > 0).then(|| {
            (
                self.plan
                    .iter()
                    .filter(|step| step["status"] == "completed")
                    .count(),
                total,
            )
        })
    }

    pub fn usage_summary(&self) -> String {
        Usage(&self.usage).summary()
    }
}

/// Normalized Pi counters for a single run. Neither total tokens nor the
/// largest request is a measurement of live context after compaction.
pub struct Usage<'a>(pub &'a Value);

impl Usage<'_> {
    fn reported(&self) -> bool {
        self.0["reported_messages"].as_u64().is_some_and(|n| n > 0)
    }

    fn complete(&self) -> bool {
        self.reported()
            && ["partial_messages", "unreported_messages", "unreported_runs"]
                .iter()
                .all(|key| self.0[*key].as_u64().unwrap_or_default() == 0)
    }

    pub fn cache_rate(&self) -> String {
        let usage = self.0;
        let rate = (|| {
            let read = usage["cacheRead"].as_u64()? as f64;
            let input =
                usage["input"].as_u64()? as f64 + read + usage["cacheWrite"].as_u64()? as f64;
            (self.complete() && input > 0.).then(|| format!("{:.1}%", 100. * read / input))
        })();
        rate.unwrap_or_else(|| "未知".into())
    }

    fn context_window(&self) -> Option<u64> {
        self.0["contextWindow"].as_u64().filter(|limit| *limit > 0)
    }

    pub fn context_fraction(&self) -> Option<f32> {
        Some(self.0["contextTokens"].as_u64()? as f32 / self.context_window()? as f32)
    }

    pub fn context_summary(&self) -> String {
        match self.context_window() {
            Some(limit) => match self.0["contextTokens"].as_u64() {
                Some(count) => format!("{count} / {limit}"),
                None => format!("未知 / {limit}"),
            },
            None => "未报告".into(),
        }
    }

    pub fn total(&self) -> String {
        match self.0["totalTokens"].as_u64().filter(|_| self.reported()) {
            Some(n) if self.complete() => n.to_string(),
            Some(n) => format!("{n}（部分）"),
            None => "未知".into(),
        }
    }

    pub fn details(&self) -> String {
        let mut lines = Vec::new();
        for (key, label) in TOKEN_COUNTS {
            // Aggregation fills missing categories with zero. In a partial
            // receipt, only non-zero subtotals can be distinguished from that.
            let count = self.0[key]
                .as_u64()
                .filter(|n| self.reported() && (*n > 0 || self.complete() || key == "totalTokens"))
                .map_or_else(|| "未知".into(), |n| format!("{n} tokens"));
            lines.push(format!("{label}  {count}"));
        }
        if let Some(peak) = self.0["peak_request_tokens"].as_u64() {
            lines.push(format!("单次请求峰值  {peak} tokens"));
        }
        if !self.complete() {
            lines.push("仅含已报告的用量".into());
        }
        lines.join("\n")
    }

    pub fn summary(&self) -> String {
        format!(
            "缓存命中率  {}\n上下文  {}\n{}",
            self.cache_rate(),
            self.context_summary(),
            self.details()
        )
    }
}

pub(super) fn workflow_summary(update: &Value) -> String {
    ["workflow", "phase", "reason", "recovery_error", "task_id"]
        .iter()
        .filter_map(|key| update[*key].as_str())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

impl Message {
    /// Keep generated instructions and the embedded definition out of task briefs.
    pub(super) fn template_request(&self) -> Option<String> {
        if self.author != "user" || self.request_id.is_some() {
            return None;
        }
        let (_, data) = self.text.rsplit_once("\nInput (JSON)\n")?;
        let value: Value = serde_json::from_str(data).ok()?;
        let request = value["request"].as_str()?;
        let current = value.get("current")?.as_object().map(|_| &value["current"]);
        let prompt = orbita::workflow::template::prompt(request, current).ok()?;
        (prompt == self.text).then(|| request.to_owned())
    }
}
