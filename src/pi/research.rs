//! Only a workflow role with native search access can reserve a public query.
use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use regex::Regex;
use serde_json::{Value, json};

use super::diagnostic;
use crate::settings::literal;
use crate::store::{Db, StaleTask, Task};
use crate::{Runtime, id, redact};

fn unavailable(summary: &str) -> Value {
    json!({"status":"unavailable", "summary":summary, "sources":[]})
}

// The authenticated extension route carries provider annotations, never assistant prose.
fn citation(source: &Value, at: i64) -> Option<Value> {
    let url = source["url"].as_str()?;
    let host = url
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    static PUBLIC_HOST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(?:[a-z0-9-]+\.)+[a-z][a-z0-9-]*$").unwrap());
    if !PUBLIC_HOST.is_match(host)
        || matches!(
            host.to_ascii_lowercase().rsplit('.').next(),
            Some("localhost" | "local" | "internal" | "onion" | "test" | "invalid" | "arpa")
        )
        || url.len() > 16_384
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
        || !public_question(url)
    {
        return None;
    }
    let clean_url = url.split('#').next().unwrap_or(url).to_owned();
    let mut detail = json!({"url": clean_url, "recorded_at": at});
    if let Some(title) = source["title"].as_str() {
        detail["title"] = json!(redact(title));
    }
    detail["kind"] = json!("provider_citation");
    for field in ["date", "version"] {
        if let Some(value) = source[field].as_str().filter(|s| !s.trim().is_empty()) {
            detail[field] = json!(redact(value));
        }
    }
    let dated = detail["date"].is_string();
    detail["date_status"] = json!(if dated { "dated" } else { "undated" });
    // URL annotations alone do not establish applicability to a current claim.
    detail["eligible_usage"] = json!("background");
    Some(detail)
}

#[derive(Default)]
pub(super) struct Evidence {
    cited: BTreeMap<String, Value>,
    searches: Vec<Value>,
}

impl Evidence {
    pub(super) fn observe(&mut self, input: &Value) -> Result<Value> {
        let receipt: Value = serde_json::from_str(input.as_str().unwrap_or_default())?;
        let at = crate::now();
        let searched = receipt["searched"] == true;
        let mut call = json!({"tool":"web_search","provider_native":true,"recorded_at":at,
            "response_index":self.searches.len()+1,"searched":searched});
        for key in ["search_count", "failed_search_count"] {
            if let Some(count) = receipt[key].as_u64() {
                call[key] = json!(count);
            }
        }
        let mut sources = BTreeMap::new();
        if searched {
            for source in crate::array_items(&receipt["sources"]) {
                if let Some(detail) = citation(source, at) {
                    sources.insert(detail["url"].as_str().unwrap().to_owned(), detail);
                }
            }
        }
        // A response can contain both valid citations and a failed search.
        if let Some(reason) = receipt["error"].as_str() {
            call["error"] = json!(diagnostic(reason));
        } else if !searched {
            // A preamble or follow-up with no search says nothing about other responses.
            call["no_search"] = json!(true);
        } else if sources.is_empty() {
            call["error"] = json!("The search response contained no usable HTTPS citations.");
        }
        if !sources.is_empty() {
            call["sources"] = json!(sources.keys().collect::<Vec<_>>());
            self.cited.extend(sources);
        }
        self.searches.push(call.clone());
        Ok(call)
    }

    pub(super) fn report(&self, markdown: &str) -> Value {
        if markdown.trim().is_empty() {
            return unavailable(
                "The web researcher did not return a final reply; conclusions cannot be verified.",
            );
        }
        let mut report = unavailable(&redact(markdown));
        report["searches"] = json!(self.searches);
        let gap = self
            .searches
            .iter()
            .rev()
            .find_map(|call| call["error"].as_str());
        if self.cited.is_empty() {
            report["gap"] = json!(
                gap.unwrap_or("No native web citations received; check Pi version and model API.")
            );
        } else {
            report["sources"] = json!(self.cited.keys().collect::<Vec<_>>());
            report["source_details"] = json!(self.cited.values().collect::<Vec<_>>());
            if let Some(reason) = gap {
                report["status"] = json!("partial");
                report["gap"] = json!(reason);
            } else {
                report["status"] = json!("researched");
            }
        }
        report
    }
}

pub(super) fn public_question(question: &str) -> bool {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
            \bfile:// | /Users/[^/\s]+/ | /home/[^/\s]+/ | [a-z]:\\Users\\
            | \bhttps?://(?:
                [^/\s]+@ | localhost\b | \[(?:::|f[cd][0-9a-f]{2}:|fe[89ab][0-9a-f]:)
                | 127\. | 10\. | 169\.254\. | 192\.168\. | 172\.(?:1[6-9]|2[0-9]|3[01])\.
                | [\w.-]+\.(?:lan|local|localhost|internal|intranet)\b
            )
            | [?&](?:token|access_token|api_key|signature|password)=
            | -----BEGIN\s[^-]*PRIVATE\sKEY-----
        ",
        )
        .unwrap()
    });
    !question.trim().is_empty()
        && !question.contains('\0')
        && redact(question) == question
        && !PRIVATE.is_match(question)
}

pub(super) struct NativeSearch<'a> {
    task: &'a Task,
    run: &'a str,
    requester: &'a str,
}

impl<'a> NativeSearch<'a> {
    pub(super) fn new(task: &'a Task, run: &'a str, requester: &'a str) -> Self {
        Self {
            task,
            run,
            requester,
        }
    }

    fn ensure_current(&self, db: &Db<'_>) -> Result<()> {
        ensure!(
            db.run_is_current(self.task, self.run)?
                && crate::workflow::same_binding(&db.get(&self.task.id)?, self.task),
            StaleTask(self.task.id.clone())
        );
        Ok(())
    }

    pub(super) fn begin_direct(
        &self,
        rt: &Runtime,
        query: &Value,
        session: &str,
    ) -> Result<Option<Value>> {
        let Some(query) = literal(query, "public search", 16_384)
            .ok()
            .filter(|q| public_question(q))
        else {
            return Ok(None);
        };
        let task = self.task;
        let version = task.data["work_version"].as_i64();
        let receipt = json!({"version":version, "request_id":id(),"mode":"direct",
            "requester":self.requester,"session_id":session,"question":query});
        rt.store.write(|db| {
            self.ensure_current(db)?;
            let limit = rt.settings.web_research_limit;
            if limit >= 0 {
                let requester = task.brainstorming_delivery().then_some(self.requester);
                let used: i64 = db.scalar(
                    "SELECT count(*) FROM events WHERE task_id=?1 AND revision=?2
                     AND kind='web_research_requested' AND json_extract(data,'$.version') IS ?3
                     AND json_extract(data,'$.interaction_id') IS NULL
                     AND (?4 IS NULL OR json_extract(data,'$.requester') = ?4)",
                    (&task.id, task.revision, version, requester),
                )?;
                if used >= limit {
                    db.event(
                        "web_research_budget_reached",
                        receipt,
                        Some(task),
                        Some(self.run),
                    )?;
                    return Ok(None);
                }
            }
            db.event(
                "web_research_requested",
                receipt.clone(),
                Some(task),
                Some(self.run),
            )?;
            Ok(Some(receipt))
        })
    }

    pub(super) fn direct_citations(
        &self,
        rt: &Runtime,
        receipt: &Value,
        role: &str,
        input: &Value,
    ) -> Result<()> {
        let mut evidence = Evidence::default();
        let mut record = crate::patch(receipt, evidence.observe(input)?);
        record["role"] = json!(role);
        let kind = if evidence.cited.is_empty() {
            "web_research_tool"
        } else {
            record["report"] = evidence
                .report("The model returned the following citations via native web search.");
            "web_research_result"
        };
        rt.store.write(|db| {
            self.ensure_current(db)?;
            db.event(kind, record, Some(self.task), Some(self.run))?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_search_excludes_common_local_identifiers() {
        for query in [
            "check https://wiki.internal/project",
            "file:///tmp/notes",
            "see /Users/example/docs/",
            "http://192.168.8.42/api",
            "Verify https://service.localhost/a",
            "Read http://[fe80::1]/x",
            "Check https://[fd21::1234]/a",
            "Check http://[::1]/x",
            "https://user:password@example.org",
            "https://example.com/?access_token=secret",
        ] {
            assert!(!public_question(query), "{query}");
        }
        assert!(public_question(
            "Verify RFC 8259 at https://www.rfc-editor.org/rfc/rfc8259"
        ));
    }

    #[test]
    fn private_provider_urls_are_not_public_evidence() {
        for url in [
            "https://host.INTERNAL/run",
            "https://service.lan/x",
            "https://example.org/?access_token=secret",
        ] {
            assert!(citation(&json!({"url":url}), 1).is_none(), "{url}");
        }
    }

    #[test]
    fn response_citations_preserve_counts_and_real_failures() -> Result<()> {
        let mut receipt = json!({"searched":true,"search_count":11,
            "sources":[{"url":"https://example.org/spec"}]});
        let mut evidence = Evidence::default();
        let call = evidence.observe(&json!(receipt.to_string()))?;
        assert_eq!(call["search_count"], 11);
        let report = evidence.report("A single response with grouped citations");
        assert_eq!(report["status"], "researched");
        assert!(report["gap"].is_null());
        assert_eq!(report["source_details"][0]["eligible_usage"], "background");

        receipt["failed_search_count"] = json!(1);
        receipt["error"] = json!("One search failed");
        let mut mixed = Evidence::default();
        mixed.observe(&json!(receipt.to_string()))?;
        let report = mixed.report("A response with a failed search");
        assert_eq!(report["status"], "partial");
        assert_eq!(report["gap"], "One search failed");
        assert_eq!(report["searches"][0]["failed_search_count"], 1);
        assert_eq!(report["sources"], json!(["https://example.org/spec"]));

        let uncited = json!({"searched":true, "search_count":5, "sources":[]});
        let call = evidence.observe(&json!(uncited.to_string()))?;
        assert!(call.get("sources").is_none());
        assert_eq!(
            evidence.report("Two separate responses")["status"],
            "partial"
        );
        let mut empty = Evidence::default();
        empty.observe(&json!(uncited.to_string()))?;
        assert_eq!(empty.report("No annotations")["status"], "unavailable");
        Ok(())
    }

    #[test]
    fn later_uncited_search_does_not_inherit_earlier_sources() -> Result<()> {
        let mut evidence = Evidence::default();
        let first = evidence.observe(&json!(
            r#"{"searched":true,"sources":[{"url":"https://example.org/first"}]}"#
        ))?;
        let second = evidence.observe(&json!(
            r#"{"searched":false,"error":"No result on second query"}"#
        ))?;
        assert_eq!(first["sources"], json!(["https://example.org/first"]));
        assert!(second.get("sources").is_none());
        assert_eq!(second["error"], "No result on second query");
        let report = evidence.report("一般规则和例外");
        assert_eq!(report["status"], "partial");
        assert_eq!(report["sources"], first["sources"]);
        assert_eq!(report["gap"], second["error"]);
        assert_eq!(report["searches"], json!([first, second]));
        let third = evidence.observe(&json!(r#"{"searched":true,"sources":[{"url":"https://example.org/third","date":"2024-01-13","version":"v2"}]}"#))?;
        assert_eq!(third["sources"], json!(["https://example.org/third"]));
        let updated = evidence.report("例外未核实");
        assert_eq!(updated["status"], "partial");
        assert_eq!(updated["source_details"][1]["date"], "2024-01-13");
        assert_eq!(updated["source_details"][1]["version"], "v2");
        assert_eq!(updated["searches"][1]["error"], second["error"]);
        Ok(())
    }

    #[test]
    fn only_completed_search_annotations_supply_sources() -> Result<()> {
        let mut evidence = Evidence::default();
        let mut receipt = json!({"searched":false,"sources":[
            {"url":"https://example.org/spec","title":"Spec"},
            {"url":"https://example.org/spec"}, {"url":"http://example.org"},
            {"url":"https://service.internal/"},{"url":"https://127.0.0.1/"},
            {"url":"https://example.org/ghp_12345678901234"}
        ]});
        let text = "[unconfirmed](https://example.org/unread)";
        evidence.observe(&json!(receipt.to_string()))?;
        assert_eq!(evidence.report(text)["status"], "unavailable");
        receipt["searched"] = json!(true);
        evidence.observe(&json!(receipt.to_string()))?;
        let report = evidence.report(text);
        assert_eq!(report["summary"], text);
        assert_eq!(report["sources"], json!(["https://example.org/spec"]));
        assert_eq!(report["source_details"][0]["kind"], "provider_citation");
        assert!(report.get("gap").is_none());
        assert_eq!(evidence.report(" ")["status"], "unavailable");
        Ok(())
    }

    #[test]
    fn default_research_does_not_stop_after_four_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
        let (task, run) = rt.store.write(|db| {
            let task = db.add_description("Public sources")?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let search = NativeSearch::new(&task, &run, "analyst-0");
        for i in 0..40 {
            assert!(
                search
                    .begin_direct(&rt, &json!(format!("source {i}")), "session")?
                    .is_some()
            );
        }
        Ok(())
    }

    #[test]
    fn brainstorming_web_allowance_is_local_to_each_requester() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n[run]\nweb_research_limit=1\n",
        )?;
        let (task, run) = rt.store.write(|db| {
            let task = db.add_fixture(
                &crate::brainstorming::spec_from_text("Check public sources")?,
                Value::Null,
                crate::store::TaskMode::Brainstorming,
            )?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        for requester in ["research_lead", "analyst-0", "analyst-0.0", "analyst-1"] {
            let search = NativeSearch::new(&task, &run, requester);
            assert!(
                search
                    .begin_direct(&rt, &json!("RFC 8259"), "first")?
                    .is_some(),
                "{requester}"
            );
            assert!(
                search
                    .begin_direct(&rt, &json!("RFC 9110"), "next")?
                    .is_none()
            );
        }
        Ok(())
    }

    #[test]
    fn changed_snapshot_body_blocks_native_search_and_late_citations() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
        let (task, run) = rt.store.write(|db| {
            let task = db.add_description("Check public standards")?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let search = NativeSearch::new(&task, &run, "analyst-0");
        let receipt = search
            .begin_direct(&rt, &json!("RFC 8259"), "session")?
            .unwrap();
        // Simulate damage without changing either stored digest or the run generation.
        rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.agent_workflow.definition.roles.web_researcher.prompt','changed') WHERE id=?",
                [&task.id],
            )?;
            Ok(())
        })?;
        let response = json!(r#"{"searched":true,"sources":[{"url":"https://example.org/spec"}]}"#);
        let late = search.direct_citations(&rt, &receipt, "web_researcher", &response);
        let retry = search.begin_direct(&rt, &json!("RFC 9110"), "retry");
        assert!(late.unwrap_err().is::<StaleTask>());
        assert!(retry.unwrap_err().is::<StaleTask>());
        assert_eq!(
            rt.store
                .task_events(&task, "web_research_requested", 10)?
                .len(),
            1
        );
        assert!(
            rt.store
                .task_events(&task, "web_research_result", 10)?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn direct_reads_store_only_verified_metadata_and_share_the_version_budget() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n[run]\nweb_research_limit=1\n",
        )?;
        let (task, run) = rt.store.write(|db| {
            let task = db.add_description("Investigate public sources")?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let search = NativeSearch::new(&task, &run, "analyst-0");
        let unknown = NativeSearch::new(&task, "unknown", "analyst-0");
        assert!(
            unknown
                .begin_direct(&rt, &json!("RFC 8259"), "unknown")
                .unwrap_err()
                .is::<StaleTask>()
        );
        assert!(
            search
                .begin_direct(&rt, &json!("https://wiki.internal/"), "private")?
                .is_none()
        );
        let receipt = search
            .begin_direct(&rt, &json!("RFC 8259"), "session")?
            .unwrap();
        search.direct_citations(
            &rt,
            &receipt,
            "web_researcher",
            &json!(
                json!({"searched":true,"sources":[{"url":"https://example.org/spec"}]}).to_string()
            ),
        )?;
        search.direct_citations(
            &rt,
            &receipt,
            "web_researcher",
            &json!(r#"{"searched":false}"#),
        )?;
        let events = |kind| {
            rt.store
                .read(|db| db.events(Some(&task.id), 10, None, Some(kind)))
        };
        let results = events("web_research_result")?;
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0]["data"]["report"]["source_details"][0]["kind"],
            "provider_citation"
        );
        let calls = events("web_research_tool")?;
        assert_eq!(calls[0]["data"]["no_search"], true);
        let retry = NativeSearch::new(&task, &run, "analyst-1");
        assert!(
            retry
                .begin_direct(&rt, &json!("RFC 8259"), "retry")?
                .is_none()
        );
        assert_eq!(events("web_research_requested")?.len(), 1);
        assert_eq!(events("web_research_budget_reached")?.len(), 1);

        rt.store.write(|db| db.abandon(&run))?;
        assert!(
            search
                .begin_direct(&rt, &json!("RFC 9110"), "old")
                .unwrap_err()
                .is::<StaleTask>()
        );
        assert!(
            search
                .direct_citations(
                    &rt,
                    &receipt,
                    "web_researcher",
                    &json!(r#"{"searched":false}"#)
                )
                .unwrap_err()
                .is::<StaleTask>()
        );
        assert_eq!(events("web_research_tool")?.len(), 1);
        Ok(())
    }
}
