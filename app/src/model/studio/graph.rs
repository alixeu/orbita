//! Logical edges shared by all Studio views. Layout belongs to the desktop.
use super::{Design, Hook, Link, Value, Workflow, reference_spans};

impl Design {
    pub fn self_call_limit(&self, id: &str) -> u8 {
        self.role(id)["self_call_limit"]
            .as_u64()
            .filter(|n| *n <= 3)
            .unwrap_or_default() as u8
    }

    pub fn prefers(&self, from: &str, to: &str) -> bool {
        self.role(from)["delegates"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == to))
    }

    pub fn references(&self, id: &str) -> Vec<String> {
        // Provider search turns handle a public query without workflow delegation.
        if self.is_web(id) {
            return Vec::new();
        }
        let mut ids: Vec<String> = Vec::new();
        // Preserve preference order, then add any other prompt references.
        if let Some(delegates) = self.role(id).get("delegates") {
            for target in delegates
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if self.role(target).is_object() && !ids.iter().any(|v| v == target) {
                    ids.push(target.to_owned());
                }
            }
        }
        let prompt = self.role(id)["prompt"].as_str().unwrap_or_default();
        for (_, target) in reference_spans(prompt) {
            if self.role(&target).is_object() && !ids.contains(&target) {
                ids.push(target);
            }
        }
        if self.self_call_limit(id) > 0 && !ids.iter().any(|target| target == id) {
            ids.push(id.to_owned());
        }
        ids
    }

    // Waiting is independent of both recommendations and prompt references.
    pub fn related_targets(&self, id: &str) -> Vec<String> {
        let mut targets = self.references(id);
        if !self.is_web(id) {
            for target in self.role(id)["wait_for"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !targets.iter().any(|v| v == target) {
                    targets.push(target.to_owned());
                }
            }
        }
        targets
    }

    // serde_json's default map is sorted by key. Traverse the ordinary calls
    // from the entry first so adding an unrelated role does not move a chain.
    pub fn ids(&self) -> Vec<String> {
        let Some(pool) = self.raw["roles"].as_object() else {
            return Vec::new();
        };
        let mut ids = Vec::with_capacity(pool.len());
        if pool.contains_key(self.entry()) {
            ids.push(self.entry().to_owned());
        }
        let mut cursor = 0;
        while cursor < ids.len() {
            for target in self.references(&ids[cursor]) {
                if !ids.contains(&target) {
                    ids.push(target);
                }
            }
            cursor += 1;
        }
        for hook in self.hooks() {
            if let Some(target) = hook.handler.strip_prefix("agent:")
                && pool.contains_key(target)
                && !ids.iter().any(|id| id == target)
            {
                ids.push(target.to_owned());
            }
        }
        for id in pool.keys() {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids
    }

    pub fn hook_filters<'a>(&'a self, hook: &Hook) -> impl Iterator<Item = &'a str> {
        let raw = super::rules::raw(self, hook);
        raw["target"].as_str().into_iter().chain(
            raw["matcher"]["conditions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| {
                    matches!(
                        item["field"].as_str(),
                        Some("input.role" | "context.role" | "receipt.role")
                    )
                })
                .filter_map(|item| item["value"].as_str()),
        )
    }

    pub fn hook_recipient(&self, hook: &Hook) -> Option<&str> {
        // notify_local uses the literal "local" even when a role has that ID.
        if hook.handler != super::rules::SEND {
            return None;
        }
        super::rules::raw(self, hook)["recipient"].as_str()
    }

    pub fn hooks(&self) -> Vec<Hook> {
        Workflow::from_definition(&self.raw)
            .map(|flow| flow.hooks)
            .unwrap_or_default()
    }

    pub fn links(&self) -> Vec<Link> {
        let mut links = Vec::new();
        for from in self.ids() {
            for to in self.references(&from) {
                links.push(Link {
                    from: from.clone(),
                    to,
                    hook: None,
                });
            }
        }
        for hook in self.hooks() {
            if let Some(to) = hook.handler.strip_prefix("agent:") {
                links.push(Link {
                    from: hook.role.clone(),
                    to: to.to_owned(),
                    hook: Some(hook),
                });
            }
        }
        links
    }
}
