use super::*;

// A parked batch lists request IDs, including any parallel requests already
// answered. Do not project a later answer or an unrelated open request onto it.
pub(super) fn detail(db: &Db<'_>, task: &Task, row: &Value) -> Result<String> {
    let data = &row["data"];
    let ids = data["request_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(data.get("request_id"))
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty());
    let mut lines = Vec::new();
    for id in ids {
        lines.push(format!("Request {id}"));
        let mut questions = Value::Null;
        let mut answers = Value::Null;
        if data["request_id"] == id {
            questions = data["questions"].clone();
            answers = data["answers"].clone();
        }
        if !questions.is_array() {
            // Some older answer events only contain choices. Walk back to the
            // request for its labels, keeping the most recent answer as of this row.
            let mut query = db.prepare_cached(
                "SELECT kind, data->'questions', data->'answers' FROM events
                 WHERE task_id=?1 AND revision=?2 AND id<?3
                   AND kind IN ('decision_requested','decision_partial','decision_answered')
                   AND data->>'request_id'=?4
                 ORDER BY id DESC",
            )?;
            let mut prior =
                query.query((&task.id, row["revision"].as_i64(), row["id"].as_i64(), id))?;
            while let Some(receipt) = prior.next()? {
                if !answers.is_array() {
                    answers = receipt.get::<_, Option<Value>>(2)?.unwrap_or_default();
                }
                questions = receipt.get::<_, Option<Value>>(1)?.unwrap_or_default();
                if questions.is_array() || receipt.get_ref(0)?.as_str()? == "decision_requested" {
                    break;
                }
            }
        }
        questions_and_answers(&mut lines, &questions, &answers);
    }
    if lines.is_empty() {
        // Older decision formats can contain stand-alone questions.
        questions_and_answers(&mut lines, &data["questions"], &data["answers"]);
        if let Some(text) = first(&[&data["question"], &data["message"], &data["phase"]]) {
            lines.push(text.to_owned());
        }
    }
    Ok(display_text(&lines.join("\n")))
}

fn questions_and_answers(lines: &mut Vec<String>, questions: &Value, answers: &Value) {
    for question in questions.as_array().into_iter().flatten() {
        if let Some(text) = question["question"].as_str() {
            let header = question["header"].as_str().unwrap_or("Question");
            lines.push(format!("{header} · {text}"));
        }
    }
    crate::chat::append_answers(lines, answers);
}
