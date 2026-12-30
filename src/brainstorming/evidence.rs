use serde_json::{Value, json};

// Limit how much research material is inlined in the Pi prompt.
// The full values remain available through the action's read-only evidence tools.
pub(crate) const INLINE_BUDGET: usize = 64_000;

pub(crate) fn prepare(context: &mut Value, mut attachments: Vec<Value>) -> Vec<Value> {
    // A verifier first sees the candidate, source material, formal objections
    // and prior review findings. Keep team opinions retrievable without showing
    // the team's verdicts or the author's self-assessment in the opening prompt.
    let independent = context["role_id"] == "verifier";
    if independent
        && let Some(candidate) = context
            .get_mut("untrusted_candidate")
            .and_then(Value::as_object_mut)
    {
        candidate.remove("summary");
    }
    if independent
        && let Some(inbox) = context
            .get_mut("untrusted_findings")
            .and_then(Value::as_array_mut)
    {
        let (critical, ordinary): (Vec<_>, Vec<_>) =
            std::mem::take(inbox).into_iter().partition(|message| {
                matches!(
                    message["intent"].as_str(),
                    Some("critical_evidence" | "request_review")
                ) || message["resolution"].is_string()
                    || message["material"] == true
                    || (message["message_id"].is_i64() && message["observed_session_id"].is_null())
            });
        *inbox = ordinary;
        if !critical.is_empty() {
            context["untrusted_disputes"] = json!(critical);
        }
    }
    let mut remaining = INLINE_BUDGET;
    let mut index = Vec::new();
    let mut probe_history = Vec::new();
    for group in [
        "review_criteria",
        "untrusted_objections",
        "untrusted_disputes",
        "untrusted_findings",
        "untrusted_memory",
        "untrusted_adjudications",
        "untrusted_related_evidence",
        "untrusted_prior_web_research",
        "untrusted_candidate_documents",
        "untrusted_review",
        "untrusted_candidate",
        "completed_topics",
        "untrusted_ideas",
        "untrusted_supplements",
        "untrusted_prior_analysis",
        "untrusted_review_batch",
        "untrusted_earlier_research",
        "untrusted_previous_draft",
        "untrusted_lead_history",
        "untrusted_failed_draft",
        "untrusted_framing",
        "overall_plan",
    ] {
        let Some(value) = context.get_mut(group).filter(|v| !v.is_null()) else {
            continue;
        };
        let bytes = value.to_string().len();
        let deliberation = independent
            && matches!(
                group,
                "completed_topics"
                    | "untrusted_ideas"
                    | "untrusted_supplements"
                    | "untrusted_earlier_research"
                    | "untrusted_framing"
                    | "overall_plan"
                    | "untrusted_findings"
            );
        if !deliberation && bytes <= remaining {
            remaining -= bytes;
            continue;
        }
        // A long question must still get the consultation prompt and tool contract.
        let consult = group == "untrusted_prior_analysis" && value["result"]["status"] == "consult";
        let items = match value.take() {
            Value::Array(items) if group == "completed_topics" => topics_and_contributions(items),
            Value::Array(items) => items,
            item => vec![item],
        };
        let start = attachments.len() + 1;
        let mut batch = Vec::new();
        for data in items {
            if group == "untrusted_supplements" && data["question"].is_string() {
                probe_history.push(json!({"target":data["target"],"question":data["question"]}));
            }
            let id = attachments.len() + 1;
            if group == "untrusted_review_batch" {
                batch.push(json!({"target":data["target"],"evidence_id":id}));
            }
            let label = data["role"]
                .as_str()
                .or_else(|| data["key"].as_str())
                .or_else(|| data["title"].as_str())
                .or_else(|| data["path"].as_str())
                .or_else(|| data["id"].as_str());
            let summary = data["summary"]
                .as_str()
                .or_else(|| data["result"]["summary"].as_str())
                .or_else(|| data["report"]["summary"].as_str())
                .or_else(|| {
                    data["text"]
                        .as_str()
                        .filter(|_| group == "untrusted_objections")
                })
                .or_else(|| data.as_str().filter(|_| group == "review_criteria"));
            let mut entry = json!({"id":id,"kind":group,"topic":data["topic"].as_str().map(preview),
                "label":label.map(preview),"untrusted_summary":summary.map(preview)});
            let contribution = if group == "untrusted_supplements" {
                &data["result"]
            } else {
                &data
            };
            let dialogue = &contribution["dialogue"];
            let result = &contribution["result"];
            // Prefer the actual opening over a previously truncated event preview.
            if let Some(text) = result["notes"]
                .as_str()
                .or_else(|| result["report"].as_str())
                .or_else(|| data["report"]["report"].as_str())
            {
                entry["untrusted_summary"] = json!(research_preview(text));
            }
            if let Some(text) = dialogue["lead"]["adopted"].as_str() {
                entry["adopted"] = json!(research_preview(text));
            }
            if let Some(limits) = dialogue["lead"].get("limits") {
                let text = match limits {
                    Value::String(s) => s.clone(),
                    Value::Array(items) => items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                if !text.is_empty() {
                    entry["limits"] = json!(research_preview(&text));
                }
            }
            if dialogue["gap"].is_object() || dialogue["prior_gap"].is_object() {
                entry["evidence_gap"] = json!("provider_policy");
            }
            if deliberation {
                entry = json!({"id":id,"kind":group});
            }
            index.push(entry);
            attachments.push(json!({"kind":group,"data":data}));
        }
        if !batch.is_empty() {
            *value = Value::Array(batch);
            continue;
        }
        *value = json!({"evidence_ids":(start..=attachments.len()).collect::<Vec<_>>()});
        if consult {
            value["result"] = json!({"status":"consult"});
        }
    }
    if !probe_history.is_empty() {
        context["untrusted_probe_history"] = Value::Array(probe_history);
    }
    if !index.is_empty() {
        context["untrusted_evidence_index"] = json!(index);
    }
    for (index, attachment) in attachments.iter_mut().enumerate() {
        attachment["id"] = json!(index + 1);
    }
    attachments
}

fn topics_and_contributions(topics: Vec<Value>) -> Vec<Value> {
    let mut entries = Vec::new();
    for mut topic in topics {
        if let Some(Value::Array(ideas)) =
            topic.as_object_mut().and_then(|node| node.remove("ideas"))
        {
            for mut idea in ideas.into_iter().filter(Value::is_object) {
                idea["topic"] = topic["title"].clone();
                idea["topic_index"] = topic["index"].clone();
                entries.push(idea);
            }
        }
        if topic["report"].is_object() {
            entries.push(topic);
        }
    }
    entries
}

// Live feedback uses only verified tool results. Settlement repeats the checks
// against the final decision, including the original quotes and assessments.
pub(crate) fn decision_gaps(full: &Value, actions: &[Value], approve: bool) -> Vec<String> {
    super::actions::decision_gaps(full, actions, approve)
}

fn research_preview(text: &str) -> String {
    let text = text.trim();
    let Some((end, _)) = text.char_indices().nth(160) else {
        return text.to_owned();
    };
    format!("{}…", &text[..end])
}

pub(crate) use crate::orchestration::research::preview;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "offline review replay"]
    fn revision_replay_partial_reads_and_reuse() -> anyhow::Result<()> {
        use crate::brainstorming::inspection;

        let path = std::env::var_os("ORBITA_REVIEW_REPLAY")
            .unwrap_or_else(|| "tests/offline/review.json".into());
        let replay: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        let docs = replay["after"].as_array().unwrap();
        let changed = replay["local"]["paths"][0].as_str().unwrap();
        assert_eq!(docs[0]["path"], changed);
        // Reconstruct the old dependency and inbound edge as Markdown links.
        let passed = &replay["local"]["passed"][0];
        assert_eq!(passed["path"], replay["review"]["checks"][0]["path"]);
        let dependency = passed["depends_on"][0].as_str().unwrap();
        let original = [
            (changed.to_owned(), "# Original".to_owned()),
            ("index.md".to_owned(), format!("[old]({changed}#original)")),
        ]
        .into();
        let mut revised = docs.clone();
        revised.push(json!({"path":passed["path"],"text":format!("[dependency]({dependency})")}));
        let report = inspection::inspect(&revised, &original);
        assert_eq!(report["broken_links"][0]["reason"], "missing_file");
        assert_eq!(report["broken_links"][0]["resolved"], dependency);
        assert_eq!(
            report["broken_inbound_count"],
            replay["inspection"]["broken_inbound_count"]
        );
        assert_eq!(
            report["broken_inbound_links"][0]["reason"],
            "missing_anchor"
        );
        let context = json!({"untrusted_candidate_documents":revised});
        let mut prior = replay["review"].clone();
        prior["status"] = json!("verified");
        prior["summary"] = json!("Previous approval");
        assert!(crate::brainstorming::review::validate(&prior, &context).is_err());
        let expected: Vec<_> = replay["docs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|doc| format!("check_document {}", doc["path"]))
            .collect();
        assert_eq!(decision_gaps(&context, &[], true), expected);
        Ok(())
    }

    #[test]
    fn independent_review_can_retrieve_team_reports_without_preloading_verdicts() {
        let mut ctx = json!({"role_id":"verifier","spec":{"objective":"目标"},"untrusted_objections":[{"text":"重要异议"}],
            "untrusted_candidate_documents":[{"text":"待核正文"}],"untrusted_candidate":{"summary":"作者自评","citations":[]},
            "completed_topics":[{"title":"判断","ideas":[{"result":{"notes":"团队一致同意"}}]}],
            "untrusted_findings":[{"summary":"相互支持"},{"intent":"critical_evidence","summary":"原始依据撤回"}]});
        let pages = prepare(&mut ctx, vec![]);
        let prompt = ctx.to_string();
        assert!(prompt.contains("重要异议") && prompt.contains("待核正文"));
        for verdict in ["团队一致同意", "相互支持"] {
            assert!(!prompt.contains(verdict));
            assert!(json!(pages).to_string().contains(verdict));
        }
        assert!(!prompt.contains("作者自评"));
        assert!(prompt.contains("原始依据撤回"));
    }

    #[test]
    fn paged_index_keeps_the_conclusion_and_review_scope_for_synthesis() {
        let finding = "既有实验仅覆盖一个样本窗口。不能推广到其他窗口，更不能把这一结论永久用于不同版本的研究。";
        let row = json!({"role":"研究员","result":{"summary":"旧预览","notes":format!("{finding}\\n{}", "长文".repeat(INLINE_BUDGET))},
            "dialogue":{"lead":{"status":"accept","adopted":"只采用基线","limits":"不能永久否决"}}});
        let mut ctx = json!({"completed_topics":[{"title":"验证","ideas":[row]}]});
        let pages = prepare(&mut ctx, vec![]);
        let index = &ctx["untrusted_evidence_index"][0];
        assert!(
            index["untrusted_summary"]
                .as_str()
                .unwrap()
                .contains(finding)
        );
        assert_eq!(index["adopted"], "只采用基线");
        assert_eq!(index["limits"], "不能永久否决");
        assert_eq!(pages[0]["data"]["result"], row["result"]);
    }

    #[test]
    fn paging_keeps_policy_gaps_visible() {
        let row = json!({"role":"核验","result":{"notes":"文".repeat(INLINE_BUDGET)},
            "dialogue":{"gap":{"reason":"provider_policy"}}});
        let mut context =
            json!({"completed_topics":[{"ideas":[row]}],"untrusted_supplements":[{"result":row}]});
        prepare(&mut context, vec![]);
        for index in 0..2 {
            assert_eq!(
                context["untrusted_evidence_index"][index]["evidence_gap"],
                "provider_policy"
            );
        }
    }
}
