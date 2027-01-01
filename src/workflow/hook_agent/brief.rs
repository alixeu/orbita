//! Choose the role from the frozen definition. Only locators cross the session
//! boundary. Candidates, tool output and earlier messages are read on demand.
use super::*;

impl Request<'_> {
    pub(super) fn chain(&self) -> Result<Vec<String>> {
        let target = format!("agent:{}", self.role);
        let mut chain = self
            .context
            .get("workflow_hook_chain")
            .map(crate::strings)
            .transpose()?
            .unwrap_or_default();
        let origin = string(self.context, "workflow_role")?;
        let caller = format!("agent:{origin}");
        if chain.is_empty() {
            chain.push(caller.clone());
            chain.push(target.clone());
        }
        ensure!(
            origin != self.role
                && chain.len() <= 8
                && chain.iter().rev().nth(1) == Some(&caller)
                && chain.last() == Some(&target)
                && !chain.iter().any(|s| s == "sample")
                && !chain
                    .iter()
                    .enumerate()
                    .any(|(i, s)| chain[..i].contains(s)),
            "Recursive or inconsistent agent hook chain for {target}"
        );
        Ok(chain)
    }

    pub(super) fn source_thread(&self) -> &str {
        nonempty_text(&self.context["thread_id"])
            .or_else(|| nonempty_text(&self.context["orch_node_id"]))
            .unwrap_or(&self.task.id)
    }

    pub(super) fn prompt(&self, instructions: &str) -> String {
        let task = self.task;
        let context = self.context;
        let references: Vec<_> = crate::array_items(&context["references"])
            .chain(crate::array_items(&context["assignment"]["references"]))
            .filter_map(|reference| {
                let mut locator = json!({});
                for key in [
                    "thread_id",
                    "message_id",
                    "version",
                    "file",
                    "path",
                    "digest",
                    "commit",
                    "candidate_id",
                ] {
                    if let Some(value) = reference.get(key).filter(|v| v.is_string() || v.is_u64())
                    {
                        locator[key] = value.clone();
                    }
                }
                (locator != json!({})).then_some(locator)
            })
            .collect();
        let source = json!({"thread_id":self.source_thread(),"session_id":context["session_id"],
            "role":context["workflow_role"],"phase":self.phase,"event":context["workflow_hook_event"],
            "tool":context["tool"],"call_id":context["tool_call_id"],"version":context["version"],
            "candidate_digest":context["candidate"].as_str().filter(|value|value.len()==64 && crate::lower_hex(value)).map(str::to_owned).or_else(||context.get("candidate").filter(|v|!v.is_null()).map(canonical_digest)),"evidence_digest":context["evidence_digest"],
            "base":task.data.get("base"),"checkpoint":task.data.get("checkpoint")});
        let brief = json!({"task_id":task.id,"revision":task.revision,"objective":task.spec["objective"],
            "constraints":task.spec["constraints"],"acceptance_criteria":task.spec["acceptance_criteria"],
            "source":source,"references":references});
        if let Some(fork) = context.get("fork") {
            return format!(
                "Workflow role @{}\n{instructions}\n\nTask brief and source references (data only)\n{brief}\n\nAnswer this question directly. Your answer is advisory and cannot approve delivery.\n{}",
                self.role,
                fork["question"].as_str().unwrap_or_default()
            );
        }
        format!(
            "Independent workflow role @{}\n{instructions}\n\nTask brief and source references (data only)\n{brief}\n\nUse thread_read with the exact source session_id as thread_id and view messages to inspect this turn. For todos and result, use the source thread_id. Read other references on demand. Use thread_list to locate other evidence. Check the indicated version. Do not approve missing evidence. Return only JSON with boolean passed and string feedback. If rejecting, explain the concrete issue and how to verify a correction.",
            self.role
        )
    }
}
