//! Compare the original request with registered work and recorded outcomes.

use anyhow::Result;
use serde_json::{Value, json};

use super::{
    plan,
    records::Scope,
    review, version,
    workflow::{self, State},
};
use crate::store::{Db, Task};

/// The user's words in order: objective, explicit constraints and acceptance, then
/// authenticated follow-up instructions. Injected defaults and model notes are excluded.
pub fn request_lines(task: &Task) -> Vec<Value> {
    let spec = &task.spec;
    let mut lines = Vec::new();
    for (key, default) in [
        ("objective", None),
        (
            "constraints",
            Some(crate::brainstorming::DEFAULT_BRAINSTORM_CONSTRAINTS),
        ),
        (
            "acceptance_criteria",
            Some(crate::brainstorming::DEFAULT_BRAINSTORM_ACCEPTANCE),
        ),
    ] {
        let value = if key == "objective" {
            spec.get("original_request").unwrap_or(&spec[key])
        } else {
            &spec[key]
        };
        if let Some(text) = value
            .as_str()
            .filter(|t| !t.trim().is_empty() && Some(*t) != default)
        {
            lines.push(json!({"source": key, "text": text}));
        }
    }
    let mut amendments = Vec::new();
    for entry in crate::interaction::visible_guidance(&task.data, "") {
        if let Some(text) = entry["text"].as_str().filter(|t| !t.trim().is_empty()) {
            amendments.push((entry["at"].as_i64(), json!({"source": "guidance", "text": text, "version": entry["version"], "action": entry["action"]})));
        }
    }
    for entry in crate::array_items(&task.data["brainstorm_decisions"]) {
        if !matches!(entry["action"].as_str(), Some("revise" | "choose")) {
            continue;
        }
        if let Some(text) = entry["reason"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| entry["choice"].as_str())
        {
            amendments.push((entry["at"].as_i64(), json!({"source":"decision", "version":entry["version"], "action":entry["action"], "choice":entry["choice"], "text":text})));
        }
    }
    amendments.sort_by_key(|(at, line)| (line["version"].as_i64(), *at));
    lines.extend(amendments.into_iter().map(|(_, line)| line));
    lines
}

pub fn milestone(task: &Task, audit: &Value) -> &'static str {
    match task.phase.as_str() {
        "done" if audit["delivered"] == true => "delivered",
        "brainstorm_deferred" => "deferred",
        "brainstorm_wait" => "waiting for operator",
        "blocked" => "blocked",
        _ => match audit["step"].as_str() {
            Some("overall") => "planning",
            Some("analyze") => "researching",
            Some("synthesize") => "revising",
            Some("verify") => "reviewing",
            Some("finalize") => "reviewing",
            _ => "unknown",
        },
    }
}

/// The scheduler replaces the active frame on redispatch. Keep completed assignments
/// visible without feeding old analysts back into the scheduler.
pub(super) fn remember_dispatch(task: &Task, data: &mut Value) -> Result<()> {
    if task.data["research_frame"]["analysts"].is_array() {
        data["brainstorm_prior_dispatches"] = Value::Array(registered_work(task)?);
    }
    Ok(())
}

pub(super) fn registered_work(task: &Task) -> Result<Vec<Value>> {
    let mut rows = task.data["brainstorm_prior_dispatches"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let analyzing = State::load(&task.data)?.step == workflow::Step::Analyze;
    let mut current = super::routing::registrations(task);
    for (index, row) in current.as_array_mut().into_iter().flatten().enumerate() {
        // During redispatch the ideas still belong to the preceding frame.
        if !analyzing
            && row["status"] == "registered"
            && task.data["research_ideas"][index]["result"].is_object()
        {
            row["status"] = json!("result_submitted");
        }
        if let Some(reason) = task.data["research_frame"]["analysts"][index]["reason"].as_str() {
            row["reason"] = json!(reason);
        }
        rows.push(row.take());
    }
    Ok(rows)
}

/// Notes for the delivery version, from immutable candidate records. The live
/// candidate field is only a fallback before the first note is frozen; delivery
/// clears that field and must not erase the history.
fn revision_note_text(db: &Db<'_>, task: &Task) -> Result<Value> {
    let history = super::candidate::revision_history(db, task)?;
    if history.is_empty() {
        let live = &task.data["brainstorm_candidate"]["contribution"]["result"]["revision_notes"];
        return Ok(live
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| json!(text))
            .unwrap_or(Value::Null));
    }
    if history.len() == 1 {
        return Ok(history[0]["revision_notes"].clone());
    }
    let text = history
        .iter()
        .map(|row| {
            let ordinal = row["ordinal"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".to_owned());
            format!(
                "[{ordinal}] {}",
                row["revision_notes"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(json!(text))
}

pub fn audit_view(db: &Db<'_>, task: &Task) -> Result<Value> {
    let state = State::load(&task.data)?;
    let ver = version(task)?;
    let scope = Scope::new(&task.id, task.revision, ver, state.epoch);
    let candidate = match &state.candidate_id {
        Some(id) => super::records::get_in_scope(db, &scope, id)?,
        None => None,
    };
    let reviews = review::records_for(db, task)?;
    let checklist = plan::checklist(db, task)?.unwrap_or_default();
    let evidence = review::evidence_digest(db, task)?;
    let latest = candidate.as_ref().and_then(|candidate| {
        review::applicable(&reviews, candidate, &evidence)?;
        review::latest(&reviews, &candidate.input_digest)
    });
    let delivered = candidate.is_some() && db.require_delivery(task, None).is_ok();
    let registrations = registered_work(task)?;
    let observation = super::observe::observe(db, task)?;
    let states = &observation["states"];
    let mut audit = json!({
        "phase": task.phase,
        "step": state.step.as_str(),
        "request": request_lines(task),
        "checklist": checklist,
        "revision_notes": revision_note_text(db, task)?,
        "registrations": registrations,
        "kickoff": task.data.get("brainstorm_kickoff").cloned().unwrap_or(Value::Null),
        "candidate": candidate.as_ref().map(|c| json!({"id": c.id, "digest": c.input_digest, "ordinal": c.body["ordinal"]})),
        "review": latest.map(|r| json!({"status": r.body["status"], "summary": r.body["summary"], "host_commands": r.body["host_commands"]})),
        "delivered": delivered,
        "approved": delivered && states["approved"] == true,
        "published": delivered && (states["pushed"] == true || states["discussion_posted"] == true),
        "blocking_reason": state.last_error,
    });
    audit["milestone"] = json!(milestone(task, &audit));
    audit["awaiting"] = json!(state.awaiting.as_ref().map(|a| a.reason.clone()));
    audit["observation"] = observation;
    Ok(audit)
}

/// Compact public status line. Never includes request text or report bodies.
pub fn summary(audit: &Value) -> String {
    if let Some(line) = audit["observation"]["homepage"]
        .as_str()
        .filter(|line| !line.is_empty())
    {
        if audit["milestone"] == "reviewing" && audit["delivered"] != true {
            return format!("reviewing · {line}");
        }
        return line.to_owned();
    }
    let mut parts = vec![
        audit["milestone"]
            .as_str()
            .unwrap_or("audit unavailable")
            .to_owned(),
    ];
    for key in ["delivered", "approved", "published"] {
        if audit[key] == true && parts[0] != key {
            parts.push(key.to_owned());
        }
    }
    parts.join(" · ")
}

fn registration_rows(audit: &Value) -> Vec<String> {
    let rows = audit["registrations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return vec!["(nothing registered yet)".to_owned()];
    }
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let title = row["title"].as_str().unwrap_or_default();
        out.push(format!(
            "{}. Research: {title} [{}]",
            index + 1,
            row["status"].as_str().unwrap_or_default()
        ));
        if row["independent"] == true {
            out.push("   Independent research".into());
        }
        if let Some(detail) = row["detail"].as_str() {
            out.push(format!("   {detail}"));
        }
        if let Some(reason) = row["reason"].as_str() {
            out.push(format!("   Reason: {reason}"));
        }
    }
    out
}

pub(crate) fn comparison(audit: &Value) -> String {
    fn sections(view: &Value) -> String {
        let mut left = Vec::new();
        for line in crate::array_items(&view["request"]) {
            let mut label = match line["source"].as_str() {
                Some(source @ ("guidance" | "decision")) => format!(
                    "{source} · {}",
                    line["action"].as_str().unwrap_or("follow-up")
                ),
                other => other.unwrap_or("objective").to_owned(),
            };
            if let Some(choice) = line["choice"].as_str().filter(|key| line["text"] != *key) {
                label.push_str(&format!(" {choice}"));
            }
            left.push(format!(
                "{label}:\n{}",
                line["text"].as_str().unwrap_or_default()
            ));
        }
        if left.is_empty() {
            left.push("(original request not stored)".to_owned());
        }
        let checklist = view["checklist"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(not provided)");
        let mut right = vec![format!("Lead checklist:\n{checklist}\n\nRegistered work:")];
        right.extend(registration_rows(view));
        let left = crate::pi::sessions::display_text(&left.join("\n\n"))
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let right = crate::pi::sessions::display_text(&right.join("\n"))
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        format!("User request\n{left}\n\nRegistered work and results\n{right}\n")
    }
    let mut out = sections(audit);
    let kickoff = &audit["kickoff"];
    if let Some(summary) = kickoff["summary"].as_str() {
        out.push_str(&format!("\nAt kickoff: {summary}\n"));
        if kickoff["registrations"].is_array() {
            let definitions = |view: &Value| {
                let mut rows = view["registrations"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for row in &mut rows {
                    if let Some(obj) = row.as_object_mut() {
                        obj.remove("reports");
                        obj.remove("status");
                    }
                }
                rows
            };
            if kickoff["request"] != audit["request"]
                || kickoff["checklist"] != audit["checklist"]
                || definitions(kickoff) != definitions(audit)
            {
                out.push_str(&sections(kickoff));
                out.push_str("\nAmendments since kickoff · current work shown above\n");
                if audit["revision_notes"].is_null() {
                    out.push_str("No revision notes recorded.\n");
                }
            }
        }
    }
    if let Some(notes) = crate::nonempty_text(&audit["revision_notes"]) {
        out.push_str("\nRevision notes\n");
        out.push_str(&crate::pi::sessions::display_text(notes));
        out.push('\n');
    }
    if !audit["candidate"].is_null() {
        let ordinal = audit["candidate"]["ordinal"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                audit["candidate"]["ordinal"]
                    .as_u64()
                    .map(|n| n.to_string())
            })
            .unwrap_or_else(|| "current".to_owned());
        out.push_str(&format!(
            "\nDraft: {ordinal} | Review: {} | {}",
            audit["review"]["status"].as_str().unwrap_or("not reviewed"),
            audit["milestone"].as_str().unwrap_or_default()
        ));
    } else {
        out.push_str(&format!(
            "\nDraft: none yet | {}",
            audit["milestone"].as_str().unwrap_or_default()
        ));
    }
    if audit["observation"].is_object() {
        out.push_str("\n\n");
        out.push_str(&super::observe::facts_text(&audit["observation"]));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kickoff_keeps_raw_input_and_shows_changes_without_public_report_tails() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let raw = "  # Heading\r\n\r\n```\n    same\n    same\r\n```\nEND  \n";
        store.write(|db| {
            let spec = crate::brainstorming::spec_from_text(raw)?;
            let mut task =
                db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)?;
            task.data["brainstorm_plan"] = json!({"checklist":"Original plan"});
            task.data["brainstorm_kickoff"] = super::super::kickoff(db, &task)?;
            task.data["brainstorm_plan"] = json!({"checklist":"Added scope"});
            task.data["operator_guidance"] =
                json!([{"text":"Check this","version":1,"action":"apply"}]);
            task.data["brainstorm_candidate"] =
                json!({"contribution":{"result":{"revision_notes":"Missed an instruction."}}});
            let mut audit = audit_view(db, &task)?;
            audit["blocking_reason"] = json!("full report SECRET");
            assert_eq!(audit["kickoff"]["request"][0]["text"], raw);
            assert_eq!(audit["kickoff"]["registrations"], json!([]));
            assert_eq!(audit["request"][0]["text"], raw);
            let text = comparison(&audit);
            for part in [
                "    same\n    same",
                "END  \n",
                "guidance · apply",
                "Original plan",
                "Added scope",
                "Missed an instruction.",
            ] {
                assert!(text.contains(part), "{text}");
            }
            assert!(!text.contains("SECRET"));
            let page = summary(&audit);
            assert!(
                page.contains("用户未确认") && page.contains("未合并"),
                "{page}"
            );
            assert!(!page.contains("已满足") && !page.contains("D2"), "{page}");
            Ok(())
        })
    }

    #[test]
    fn redispatch_preserves_first_checklist_and_separates_research_results() -> Result<()> {
        use super::super::{Contribution, record_step};
        let (_dir, store) = crate::test_support::store()?;
        let task = store.write(|db| {
            let spec = super::super::spec_from_text("Compare options")?;
            let task = db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)?;
            db.test_transition(
                &task,
                "brainstorm_plan",
                "start",
                task.data.clone(),
                json!({}),
            )
        })?;
        let run = store.write(|db| db.start(&task))?;
        let update = |text: &str| {
            store.record_todo_list(
                &task,
                &run,
                "brainstorm_overall",
                "research_lead",
                Some(version(&task)?),
                &json!([{"text":text,"status":"pending"}]),
            )
        };
        update("Review cost")?;
        let first = store.get(&task.id)?.data["brainstorm_kickoff"].clone();
        update("Compare costs and risks")?;
        assert_eq!(first["checklist"], "- [ ] Review cost");
        let frame = |source: &Task, phase: &str, title: &str| -> Result<Contribution> {
            let mut result = super::super::research_tests::staged_frame(source, phase, &[title])?;
            let job = &mut result["analysts"][0];
            job["title"] = json!(title);
            job["independent"] = json!(true);
            job["reason"] = json!("Missing evidence");
            Ok(Contribution {
                role: "research_lead".into(),
                result,
                dialogue: Value::Null,
            })
        };
        let cost = frame(&task, "brainstorm_overall", "Cost")?;
        let next = store.write(|db| record_step(db, &task, &run, "base", "overall", &cost))?;
        let audit = store.read(|db| audit_view(db, &next))?;
        assert_eq!(audit["kickoff"], first);
        assert_eq!(audit["registrations"][0]["title"], "Cost");
        assert_eq!(audit["registrations"][0]["independent"], true);
        let ready = store.write(|db| {
            let mut data = next.data.clone();
            data["research_ideas"] = json!([{"result":{"summary":"Private result"}}]);
            let mut state = State::load(&data)?;
            state.step = workflow::Step::Synthesize;
            state.store_into(&mut data);
            db.test_transition(&next, "brainstorm_plan", "research_done", data, json!({}))
        })?;
        let run = store.write(|db| db.start(&ready))?;
        let next = store.write(|db| {
            record_step(
                db,
                &ready,
                &run,
                "base",
                "synthesize",
                &frame(&ready, "brainstorm_synthesize", "Risk")?,
            )
        })?;
        let audit = store.read(|db| audit_view(db, &next))?;
        assert_eq!(audit["kickoff"], first);
        let text = comparison(&audit);
        assert!(text.contains("Cost [result_submitted]"));
        assert!(text.contains("Risk [registered]"));
        assert!(text.contains("Missing evidence"));
        assert!(!text.contains("Private result"));
        assert_eq!(audit["registrations"].as_array().unwrap().len(), 2);
        Ok(())
    }

    #[test]
    fn first_plan_is_visible_before_draft_and_survives_checklist_updates() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let raw = format!("<private>\n{}END-MARKER", "repeated line\n".repeat(1500));
        let (task, run) = store.write(|db| {
            let spec = super::super::spec_from_text(&raw)?;
            let task = db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let update = |text: &str| {
            store.record_todo_list(
                &task,
                &run,
                "brainstorm_overall",
                "research_lead",
                Some(version(&task)?),
                &json!([{"text":text,"status":"completed"}]),
            )
        };
        update("Evaluate risks")?;
        let task = store.get(&task.id)?;
        let first = store.read(|db| audit_view(db, &task))?;
        assert!(first["candidate"].is_null());
        assert_eq!(first["kickoff"]["checklist"], "- [x] Evaluate risks");
        assert_eq!(first["kickoff"]["registrations"], json!([]));
        assert_eq!(first["kickoff"]["request"][0]["text"], raw);
        let text = comparison(&first);
        assert!(text.contains("(nothing registered yet)"));
        let page = summary(&first);
        assert!(page.contains("用户未确认"), "{page}");
        update("Updated checklist")?;
        let updated = store.get(&task.id)?;
        let current = store.read(|db| audit_view(db, &updated))?;
        assert_eq!(current["kickoff"], first["kickoff"]);
        assert_eq!(
            super::super::revised_data(&updated)?["brainstorm_kickoff"],
            first["kickoff"]
        );
        let text = comparison(&current);
        assert!(text.contains("END-MARKER"));
        assert!(text.contains("Updated checklist"));
        assert!(text.contains("Amendments since kickoff"));
        let page = summary(&current);
        assert!(
            page.contains("用户未确认") && !page.contains("目标记录均已闭合"),
            "{page}"
        );
        Ok(())
    }

    #[test]
    fn request_lines_skip_injected_defaults_and_keep_guidance_order() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = crate::store::Store::open(&dir.path().canonicalize()?)?;
        let mut task = store.write(|db| {
            let spec = json!({"title":"t","objective":"Write a plan.","constraints":crate::brainstorming::DEFAULT_BRAINSTORM_CONSTRAINTS,"acceptance_criteria":"Keep it short."});
            db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)
        })?;
        task.data["operator_guidance"] =
            json!([{"node":"","text":"Also add risks.","version":1,"action":"guide"}]);
        let lines = request_lines(&task);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2]["source"], "guidance");
        Ok(())
    }

    #[test]
    fn revision_notes_come_from_records_after_the_live_candidate_is_cleared() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut task = store.write(|db| {
            let spec = super::super::spec_from_text("Draft the plan.")?;
            db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)
        })?;
        store.write(|db| {
            let scope = Scope::new(&task.id, task.revision, version(&task)?, 1);
            for n in 1..=6 {
                let mut body = json!({
                    "ordinal": n,
                    "documents": [{"path": "proposal.md", "text": format!("body {n}")}]
                });
                if n > 1 {
                    body["revision_notes"] = json!(format!("returned finding {n}"));
                }
                super::super::records::insert_idempotent(
                    db,
                    &scope,
                    super::super::records::RecordKind::Candidate,
                    &format!("note-{n}"),
                    &format!("digest-{n}"),
                    None,
                    None,
                    None,
                    None,
                    None,
                    &body,
                )?;
            }
            Ok(())
        })?;
        task.data["brainstorm_candidate"] =
            json!({"contribution":{"result":{"revision_notes":"live fake note"}}});
        let audit = store.read(|db| audit_view(db, &task))?;
        let notes = audit["revision_notes"].as_str().unwrap();
        for n in 2..=6 {
            assert!(notes.contains(&format!("returned finding {n}")), "{notes}");
        }
        assert!(notes.contains("[2]"), "{notes}");
        assert!(!notes.contains("live fake note"), "{notes}");
        task.data["brainstorm_candidate"] = Value::Null;
        let cleared = store.read(|db| audit_view(db, &task))?;
        assert_eq!(cleared["revision_notes"], audit["revision_notes"]);
        let rendered = comparison(&cleared);
        assert_eq!(
            rendered.matches("returned finding ").count(),
            5,
            "{rendered}"
        );
        Ok(())
    }
}
