use super::*;
use crate::brainstorming::{candidate, document_digest, local_actor, test_delivery};
use crate::orchestration::research::Contribution;
use crate::store::{Db, Task};
use crate::{engine, settings::spec_from_text, test_support::local_runtime};

const CONFIG: &str = "[project]\nallowed_paths=['src/**']\n[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n";

fn deliver(db: &Db<'_>, task: &Task, n: i64, body: &str) -> Result<Task> {
    let manifest = json!({"format":1,"base":"a".repeat(40),"summary":format!("摘要 {n}"),
        "paths":["guide.md"],"citations":["private-citation"]});
    let documents = json!({"guide.md":body,"loop-manifest.json":manifest.to_string()});
    let prompt = json!({"id":format!("abcdef12345{n}"),"kind":"final","version":n,"question":"确认本版？",
        "digest":document_digest(&documents)?,"documents":documents,"optional":true});
    test_delivery(db, task, &prompt)
}

#[test]
fn review_evidence_only_includes_public_draft_and_summary() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, mut code) = store.write(|db| {
        let topic = db.add_topic("Draft a guide.")?;
        assert_eq!(review_evidence(&topic)?, "");
        Ok((
            deliver(db, &topic, 1, "Public guide token=hidden-body")?,
            db.add_description("Implement a parser.")?,
        ))
    })?;
    let data = &mut task.data;
    data["brainstorm_review"] = json!({"summary":"Check token=hidden-review", "status":"verified",
        "host_commands":[{"output":"private-log"}]});
    data["brainstorm_decision"] = json!({"action":"approve"});
    let evidence = review_evidence(&task)?;
    assert!(evidence.starts_with("Review\nCheck token=[redacted]\n\n"));
    assert!(evidence.contains("guide.md") && evidence.contains("Public guide token=[redacted]"));
    for excluded in [
        "hidden-",
        "private-",
        "loop-manifest.json",
        "verified",
        "approve",
        "复核通过",
    ] {
        assert!(!evidence.contains(excluded), "{excluded}");
    }
    code.data = task.data.clone();
    assert_eq!(review_evidence(&code)?, "");

    task.phase = "brainstorm_deferred".into();
    let data = &mut task.data;
    data["brainstorm_documents"] = Value::Null;
    data["brainstorm_candidate"] = json!({"contribution":{"result":{
        "documents":[{"path":"notes.md","text":"pending work"}]}}});
    let pending = review_evidence(&task)?;
    assert!(pending.contains("INCOMPLETE") && pending.contains("pending work"));
    assert!(!pending.contains("复核通过"));
    let data = &mut task.data;
    data["brainstorm_candidate"] = Value::Null;
    assert!(review_evidence(&task)?.ends_with("Saved proposal unavailable."));
    Ok(())
}

#[test]
fn review_evidence_redacts_the_whole_input_before_the_byte_limit() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let mut task = store.write(|db| db.add_topic("Review this draft."))?;
    let limit = 256 * 1024;
    let prefix = "a".repeat(limit - "Review\n".len() - 16);
    let data = &mut task.data;
    data["brainstorm_review"] = json!({"summary":format!("{prefix} ghp_{}", "b".repeat(36))});
    assert_eq!(
        review_evidence(&task)?,
        format!("Review\n{prefix} [redacted]")
    );
    let data = &mut task.data;
    data["brainstorm_review"]["summary"] = json!("草".repeat(limit / 3 + 1));
    let evidence = review_evidence(&task)?;
    assert!(evidence.len() <= limit && evidence.ends_with("\n[Evidence truncated]"));
    Ok(())
}

#[test]
fn detail_projection_survives_interleaved_revision() -> Result<()> {
    use crate::workflow::actions;
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let first = rt
        .store
        .write(|db| deliver(db, &db.add_topic("Draft a guide.")?, 1, "first contents"))?;
    let id = &first.id;
    let cards = actions::list(&rt, id)?;
    assert!(!cards.is_empty());
    let results = read(&rt, id)?;
    rt.store.read(|db| {
        let status = rt.workflow_status_in(db, id)?;
        // Commit on a second connection after the reader has pinned its WAL snapshot.
        rt.store.write(|writer| {
            let revised = writer.brainstorm_decide(
                &first,
                "abcdef123451",
                "revise",
                None,
                Some("Update the guide."),
                local_actor()?,
            )?;
            deliver(writer, &revised, 2, "revised contents")
        })?;
        assert_eq!(rt.workflow_status_in(db, id)?["pending"], status["pending"]);
        let task = db.get(id)?;
        assert_eq!(actions::list_in(&rt, db, &task)?, cards);
        assert_eq!(read_in(&rt, db, &task)?, results);
        Ok(())
    })?;
    assert_ne!(actions::list(&rt, id)?, cards);
    assert_eq!(read(&rt, id)?["versions"][0]["version"], 2);
    Ok(())
}

#[test]
fn file_access_does_not_count_as_command_verification() {
    let checks = [
        json!({"tool":"read", "success":true, "output_excerpt":"private"}),
        json!({"tool":"list_files", "success":true}),
        json!({"tool":"bash", "success":false, "diagnostic":"private"}),
    ];
    let review = documents::project_review("revise", &checks);
    assert_eq!(review["verified"], false);
    assert_eq!(review["reads"]["succeeded"], 1);
    assert_eq!(review["listings"]["succeeded"], 1);
    assert_eq!(review["commands"], json!({"total":1,"succeeded":0}));
    assert!(!review.to_string().contains("private"));
}

#[test]
fn versions_show_only_sealed_files_and_skip_incomplete_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| {
        let first = deliver(db, &db.add_topic("Draft a guide.")?, 1, "first contents")?;
        let revised = db.brainstorm_decide(
            &first,
            "abcdef123451",
            "revise",
            None,
            Some("Update the guide."),
            local_actor()?,
        )?;
        deliver(db, &revised, 2, "revised contents token=hidden-value")
    })?;
    let result = read(&rt, &task.id[..8])?;
    let versions = result["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{result}");
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["summary"], "摘要 2");
    let delivery = &versions[0]["delivery"];
    assert_eq!(delivery["delivered"], true);
    assert_eq!(delivery["evaluation"]["verified"], true);
    assert_eq!(delivery["evaluation"]["commands"]["total"], 0);
    assert_eq!(delivery["files"][0]["path"], "guide.md");
    assert_eq!(
        delivery["files"][0]["content"],
        "revised contents token=[redacted]"
    );
    assert_eq!(
        versions[1]["delivery"]["files"][0]["content"],
        "first contents"
    );
    assert_ne!(delivery["candidate"], versions[1]["delivery"]["candidate"]);
    let body = versions[0]["body"].as_str().unwrap();
    assert!(body.contains("revised contents token=[redacted]"));
    assert!(body.contains("Test delivery review."));
    assert_eq!(versions[1]["version"], 1);
    assert_eq!(versions[1]["summary"], "摘要 1");
    assert!(
        versions[1]["body"]
            .as_str()
            .unwrap()
            .contains("first contents")
    );
    assert_eq!(result["comparison"], "v1 → v2\n新增或修改 · guide.md");
    for private in ["private-citation", "loop-manifest.json", "hidden-value"] {
        assert!(!result.to_string().contains(private));
    }
    assert_eq!(rt.store.get(&task.id)?, task);
    rt.store.write(|db| {
        assert_eq!(
            db.execute(
                "DELETE FROM work_records WHERE task_id=?1 AND version=1 AND kind='delivery'",
                [&task.id]
            )?,
            1
        );
        Ok(())
    })?;
    let partial = read(&rt, &task.id)?;
    assert_eq!(partial["versions"], json!([versions[0]]));
    assert!(
        partial["comparison"]
            .as_str()
            .unwrap()
            .contains("v1 回执不完整")
    );
    Ok(())
}

#[test]
fn live_candidate_is_bounded_and_cannot_be_replaced_with_unsealed_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task=rt.store.write(|db|{
        let task=db.add_topic("Draft notes.")?;
        let mut data=task.data.clone();
        let submission=Contribution{role:"research_lead".into(),dialogue:json!("private-dialogue"),
            result:json!({"summary":"New candidate","documents":[{"path":"notes.md","text":"草".repeat(BODY_LIMIT+1)}],"revision_notes":"clarify scope"})};
        candidate::freeze(db,&task,"run","overall",&submission,&mut data)?;
        db.test_transition(&task,"brainstorm_plan","brainstorm_candidate",data,json!({}))
    })?;
    let result = read(&rt, &task.id)?;
    let row = &result["versions"][0];
    assert_eq!(row["title"], "v1 · 候选稿");
    assert_eq!(row["summary"], "New candidate");
    let body = row["body"].as_str().unwrap();
    assert_eq!(row["delivery"]["delivered"], false);
    assert_eq!(row["delivery"]["truncated"], true);
    assert!(row["delivery"]["evaluation"].is_null());
    let file = &row["delivery"]["files"][0];
    let content = file["content"].as_str().unwrap();
    assert!(content.ends_with('…'));
    assert!(content.chars().count() + "notes.md".len() <= BODY_LIMIT + 1);
    assert!(body.contains("clarify scope") && body.ends_with('…'));
    assert!(body.chars().count() <= BODY_LIMIT + 1);
    assert!(!result.to_string().contains("private-dialogue"));
    rt.store.write(|db| {
        let mut data = task.data.clone();
        data["brainstorm_candidate"]["contribution"]["result"]["documents"][0]["text"] =
            json!("unsealed");
        db.test_transition(&task, &task.phase, "fixture", data, json!({}))
    })?;
    assert_eq!(read(&rt, &task.id)?["versions"], json!([]));
    Ok(())
}

#[test]
fn commit_checks_and_review_are_bound_to_the_exact_head_and_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let head = "b".repeat(40);
    let task=rt.store.write(|db|{
        let old=db.add_description("Implement the parser.")?;
        db.event("candidate",json!({"checkpoint":"c".repeat(40),"summary":"First revision"}),Some(&old),None)?;
        let task=db.revise(&old,&spec_from_text("Handle empty strings.")?,None)?;
        let binding=json!({"base":"a".repeat(40),"head":head,"policy":rt.settings.policy,"revision":task.revision});
        let validation=crate::patch(&binding,json!({"checks":{"test":{"exit":0,"output":"private-logs"}}}));
        let review=crate::patch(&binding,json!({"verdict":"approve","summary":"Handles empty input."}));
        let candidate=db.patch_task(&task,"check","candidate",json!({"candidate":head,"base":binding["base"],"policy":binding["policy"]}),
            json!({"checkpoint":head,"summary":"Parser update token=hidden-value"}))?;
        let checked=db.patch_task(&candidate,"review","checks_passed",json!({"validation":validation,"review":review}),json!({"validation":validation}))?;
        let approved=engine::review::test_bound_approval(db,&checked)?;
        engine::review::require_approval(db,&approved,&rt.settings.policy)?;
        Ok(approved)
    })?;
    let result = read(&rt, &task.id)?;
    let row = &result["versions"][0];
    assert_eq!(row["title"], "v2 · 复核通过", "{result}");
    assert_eq!(row["summary"], "Parser update token=[redacted]");
    let body = row["body"].as_str().unwrap();
    for visible in [&head, "检查 · test · 通过", "Handles empty input."] {
        assert!(body.contains(visible));
    }
    for private in ["other-check", "private-logs", "hidden-value"] {
        assert!(!result.to_string().contains(private));
    }
    assert_eq!(result["versions"][1]["summary"], "First revision");
    assert!(result["comparison"].as_str().unwrap().contains(&head));
    // Any new check cycle invalidates approval, even if it targets a different
    // commit. Its results must not appear on this candidate either.
    rt.store.write(|db| {
        db.event(
            "checks_passed",
            json!({"validation":{
                "revision":task.revision,"head":"d".repeat(40),"checks":{"other-check":{"exit":0}}
            }}),
            Some(&task),
            None,
        )
    })?;
    let stale = read(&rt, &task.id)?;
    assert_eq!(stale["versions"][0]["title"], "v2 · 候选提交");
    assert!(!stale.to_string().contains("other-check"));
    assert!(!stale.to_string().contains("Handles empty input."));
    rt.store.write(|db| {
        assert_eq!(
            db.execute(
                "DELETE FROM events WHERE task_id=?1 AND kind='checks_passed' AND json_extract(data,'$.validation.head')=?2",
                [&task.id, &"d".repeat(40)]
            )?,1
        );
        engine::review::require_approval(db,&task,&rt.settings.policy)?;
        assert_eq!(
            db.execute(
                "DELETE FROM events WHERE task_id=?1 AND kind='candidate_approved'",
                [&task.id]
            )?,
            1
        );
        Ok(())
    })?;
    let without = read(&rt, &task.id)?;
    assert_eq!(without["versions"][0]["title"], "v2 · 候选提交");
    assert!(!without.to_string().contains("Handles empty input."));
    Ok(())
}

#[test]
fn usage_includes_subtasks_before_any_candidate_exists() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task=rt.store.write(|db|{
        let parent=db.add_description("Build the parser.")?;
        let run=db.start(&parent)?;
        let group=db.split_task(&parent,&[spec_from_text("First")?,spec_from_text("Second")?],
            json!({"base":"base","policy":"policy","plan":"Both"}),json!({}),&run)?;
        let child=db.get(group.data["children"][0].as_str().unwrap())?;
        for (item,tokens) in [(&parent,5),(&child,11)] {
            db.event("pi_session",json!({"role":"lead","session_file":"private-session"}),Some(item),None)?;
            db.event("pi_trace",json!({"type":"message_end","loop_role":"lead","message":{"role":"assistant","content":"private-chat","usage":{"totalTokens":tokens}}}),Some(item),None)?;
        }
        Ok(group)
    })?;
    let result = read(&rt, &task.id)?;
    assert_eq!(result["versions"], json!([]));
    assert_eq!(result["usage"]["totals"]["total"], 16);
    assert_eq!(result["usage"]["sessions"]["starts"], 2);
    assert!(!result.to_string().contains("private-"));
    Ok(())
}
