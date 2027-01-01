use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{BODY_LIMIT, MAX_VERSIONS, text, version};
use crate::brainstorming::{bundle, candidate, review};
use crate::orchestration::{records::Record, workflow};
use crate::store::{Db, Task};
use crate::{array_items, string};

pub(super) fn read(db: &Db<'_>, task: &Task) -> Result<(Vec<Value>, String)> {
    let Ok(current) = workflow::version(task) else {
        return Ok((vec![], "缺少成果版本记录。".into()));
    };
    // Versions can skip numbers, or cross a task revision on specification
    // replacement. Resolve each delivery against its own receipt and epoch.
    let prior: Vec<(i64, i64)> = db.rows(
        "SELECT revision,version FROM work_records
         WHERE task_id=?1 AND revision BETWEEN 1 AND ?2 AND kind='delivery'
           AND version>0 AND version<?3
         UNION SELECT revision, json_extract(data,'$.version') AS v FROM events
         WHERE task_id=?1 AND revision BETWEEN 1 AND ?2 AND kind='work_step'
           AND json_extract(data,'$.delivered')=1 AND json_type(data,'$.version')='integer'
           AND v>0 AND v<?3 ORDER BY version DESC LIMIT ?4",
        (&task.id, task.revision, current, MAX_VERSIONS),
        |row| row.try_into(),
    )?;
    let mut versions = Vec::new();
    let mut comparison = Vec::new();
    let mut newer = None;
    let mut append = |n, result: Result<(Value, Record)>| {
        let Ok((row, record)) = result else {
            comparison.push(format!("v{n} 回执不完整，已跳过。"));
            return;
        };
        if let Some((next, ref files)) = newer
            && let Some(changes) = candidate::revision_changes(&record.body, files)
        {
            let mut lines = vec![format!("v{n} → v{next}")];
            for (field, label) in [("changed_or_added", "新增或修改"), ("removed", "移除")] {
                for path in array_items(&changes[field]).filter_map(Value::as_str) {
                    lines.push(format!("{label} · {path}"));
                }
            }
            if lines.len() == 1 {
                lines.push("文件内容未变".into());
            }
            comparison.push(lines.join("\n"));
        }
        newer = Some((n, record.body));
        versions.push(row);
    };
    let delivered = task.data["brainstorm_documents"].is_object();
    let has_current = delivered || task.data["work_state"]["candidate_id"].is_string();
    if has_current {
        append(current, render(db, task, delivered));
    }
    let mut source = None;
    for (revision, n) in prior
        .into_iter()
        .take(MAX_VERSIONS - usize::from(has_current))
    {
        let source = source.get_or_insert_with(|| task.clone());
        source.revision = revision;
        let result = db
            .brainstorm_export_version(source, n)
            .and_then(|archived| render(db, &archived, true));
        append(n, result);
    }
    Ok((versions, comparison.join("\n\n")))
}

pub(super) fn project_review(status: &str, checks: &[Value]) -> Value {
    // host_commands also records reads and directory listings. Only expose
    // bounded counts, never tool arguments, diagnostics or output excerpts.
    let counts = |tools: &[&str]| {
        let matching = checks.iter().filter(|check| {
            check["tool"]
                .as_str()
                .is_some_and(|name| tools.contains(&name))
        });
        let succeeded = matching
            .clone()
            .filter(|check| check["success"] == true)
            .count();
        json!({"succeeded": succeeded, "total": matching.count()})
    };
    json!({
        "verified": status == "verified",
        "reads": counts(&["read", "read_input"]),
        "listings": counts(&["list_files"]),
        "commands": counts(&["bash"]),
    })
}

fn render(db: &Db<'_>, task: &Task, delivered: bool) -> Result<(Value, Record)> {
    let state = workflow::State::load(&task.data)?;
    let scope = state.scope(task)?;
    let (record, summary, label) = if delivered {
        db.require_delivery(task, None)?;
        let record = candidate::current(db, task, &scope)?.context("Missing candidate.")?;
        let manifest =
            bundle::metadata(&task.data["brainstorm_documents"])?.context("Missing manifest.")?;
        let visible = task.brainstorm_documents()?;
        ensure!(
            array_items(&record.body["documents"])
                .map(|doc| (doc["path"].as_str(), doc["text"].as_str()))
                .eq(visible.iter().map(|&(path, body)| (Some(path), Some(body)))),
            "Candidate differs from delivery."
        );
        (record, manifest.summary, "已交付")
    } else {
        let record = candidate::checked(db, task, &scope)?;
        let summary = task.data["brainstorm_candidate"]["contribution"]["result"]["summary"]
            .as_str()
            .unwrap_or_default();
        (record, summary.to_owned(), "候选稿")
    };
    let mut lines = vec![format!(
        "候选 {} · {}",
        record.body["ordinal"].as_u64().unwrap_or_default(),
        record.id
    )];
    let mut evaluation = None;
    let reviews = review::records_for(db, task)?;
    let evidence = review::evidence_digest(db, task)?;
    if let Some(status) = review::applicable(&reviews, &record, &evidence)
        && let Some(receipt) = review::latest(&reviews, &record.input_digest)
    {
        let label = if status == "verified" {
            "通过"
        } else {
            "需修改"
        };
        let detail = receipt.body["summary"].as_str().unwrap_or_default();
        lines.push(format!("复核{label} · {}", text(detail, 1_000)));
        let checks = array_items(&receipt.body["host_commands"]);
        evaluation = Some(project_review(status, checks.as_slice()));
        if !checks.as_slice().is_empty() {
            let passed = checks.clone().filter(|c| c["success"] == true).count();
            lines.push(format!("命令校验 · 通过 {passed}/{}", checks.len()));
        }
    } else {
        lines.push("暂无匹配的复核回执".into());
    }
    if let Some(notes) = record.body["revision_notes"].as_str() {
        lines.push(format!("修订说明 · {}", text(notes, 1_000)));
    }
    let mut files = Vec::new();
    let mut remaining = BODY_LIMIT;
    let mut truncated = false;
    for doc in array_items(&record.body["documents"]) {
        let path = string(doc, "path")?;
        let body = string(doc, "text")?;
        lines.push(format!("\n## {path}\n\n{body}"));
        if remaining == 0 {
            truncated = true;
            continue;
        }
        let path = text(path, remaining);
        let path_len = path.chars().count();
        if path_len > remaining {
            truncated = true;
            remaining = 0;
            continue;
        }
        remaining -= path_len;
        let content = text(body, remaining);
        let length = content.chars().count();
        truncated |= length > remaining;
        remaining = remaining.saturating_sub(length);
        files.push(json!({"path":path,"content":content}));
    }
    let title = format!("v{} · {label}", scope.version);
    let mut row = version(scope.version, &title, &summary, &lines.join("\n"));
    row["delivery"] = json!({
        "files":files, "truncated":truncated, "evaluation":evaluation,
        "candidate":text(&record.id, 120), "delivered":delivered,
    });
    Ok((row, record))
}
