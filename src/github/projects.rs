use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;

use super::{AppScope, Github, robots::error_report};
use crate::{
    now,
    settings::{ProjectBoard, digest},
    store::Task,
    string,
    workspace::verify_origin,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const PROJECTS_TOKEN_FILE: &str = "github-projects-token";

fn board_option<'a>(task: &Task, board: &'a ProjectBoard) -> &'a str {
    match task.phase.as_str() {
        "plan" | "queued" | "brainstorm_plan" => &board.queued,
        "ci" => board.review.as_deref().unwrap_or(&board.active),
        "blocked" if crate::positive_id(&task.data["pr"]).is_some() && board.review.is_some() => {
            board.review.as_deref().unwrap_or(&board.blocked)
        }
        "blocked" | "brainstorm_wait" | "brainstorm_deferred" => &board.blocked,
        "done" => &board.done,
        "cancelled" => &board.cancelled,
        _ => &board.active,
    }
}

impl Github<'_> {
    fn board_personal_token(
        &self,
        board: &ProjectBoard,
        binding: &Value,
    ) -> Result<Option<String>> {
        let Some(personal) = &board.personal else {
            return Ok(None);
        };
        ensure!(
            binding["actor"] == personal.github_user_id,
            "The personal Projects writer must match the bound GitHub account."
        );
        verify_origin(&self.rt.root, &self.cfg.repository)?;
        let path = self.rt.store.directory.join(PROJECTS_TOKEN_FILE);
        let file = crate::state::open_nofollow(&path).with_context(|| {
            format!(
                "Open the personal Projects API token at {}.",
                path.display()
            )
        })?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.mode() & 0o077 == 0,
            "The personal Projects API token must be a regular file accessible only to its owner."
        );
        let mut raw = io::read_to_string(file.take(4097))?;
        ensure!(
            raw.len() <= 4096,
            "The personal Projects API token file is too large."
        );
        raw.truncate(raw.trim_end().len());
        let user = self.bearer_api("GET", "/user", &raw, None)?;
        ensure!(
            user["id"] == personal.github_user_id && user["type"] == "User",
            "The GitHub API token belongs to a different account than the personal Projects writer."
        );
        let repo = self.bearer_api(
            "GET",
            &format!("/repos/{}", self.cfg.repository),
            &raw,
            None,
        )?;
        self.check_binding(binding, &repo, &user)?;
        Ok(Some(raw))
    }

    fn board_graphql(&self, token: Option<&str>, query: &str, variables: Value) -> Result<Value> {
        match token {
            Some(token) => self.graphql_with_token(token, query, variables),
            None => self.graphql_with_writer(AppScope::Projects, query, variables),
        }
    }

    fn load_board_field(&self, board: &ProjectBoard, token: Option<&str>) -> Result<String> {
        let data = self.board_graphql(token, "query($id:ID!){node(id:$id){... on ProjectV2SingleSelectField{id name project{id public closed owner{__typename ... on User{databaseId}}} options{id}}}}",json!({"id":board.status_field_id}))?;
        let field = &data["node"];
        ensure!(
            field["id"] == board.status_field_id && field["project"]["id"] == board.project_id,
            "Project status field does not belong to the configured board."
        );
        if let Some(personal) = &board.personal {
            let project = &field["project"];
            ensure!(
                project["public"] == false
                    && project["closed"] == false
                    && project["owner"]["__typename"] == "User"
                    && project["owner"]["databaseId"] == personal.github_user_id,
                "Personal Projects writes require an open private board owned by the configured account."
            );
        }
        let options = field["options"]
            .as_array()
            .context("Missing status options.")?;
        for id in [
            &board.queued,
            &board.active,
            &board.blocked,
            &board.done,
            &board.cancelled,
        ]
        .into_iter()
        .chain(board.review.as_ref())
        {
            ensure!(
                options.iter().any(|o| o["id"] == id.as_str()),
                "Configured Project status option is unavailable."
            );
        }
        Ok(string(field, "name")?.to_owned())
    }

    fn update_board_item(
        &self,
        task: &Task,
        board: &ProjectBoard,
        field_name: &str,
        option: &str,
        token: Option<&str>,
    ) -> Result<Option<(String, Option<String>)>> {
        let number = task.issue.context("Expected linked Issue.")?;
        let issue = match token {
            Some(token) => self.bearer_api(
                "GET",
                &format!("/repos/{}/issues/{number}", self.cfg.repository),
                token,
                None,
            )?,
            None => self.issue(number)?,
        };
        ensure!(
            issue["number"] == number && issue["pull_request"].is_null(),
            "Expected the linked Issue."
        );
        if let Some(personal) = &board.personal {
            let tracked = issue["labels"].as_array().is_some_and(|labels| {
                labels.iter().any(|label| {
                    label["name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&personal.issue_label))
                })
            });
            if !tracked
                || (issue["state"] == "closed" && option != board.done && option != board.cancelled)
            {
                return Ok(None);
            }
        }
        let content = string(&issue, "node_id")?;
        self.guard(Some(task))?;
        // GitHub returns the existing item when content already belongs to this project.
        let data = self.board_graphql(token,
            "mutation($project:ID!,$content:ID!,$name:String!){addProjectV2ItemById(input:{projectId:$project,contentId:$content}){item{id project{id url} content{... on Issue{id}} fieldValueByName(name:$name){... on ProjectV2ItemFieldSingleSelectValue{optionId field{... on ProjectV2SingleSelectField{id}}}}}}}",
            json!({"project":board.project_id,"content":content,"name":field_name}))?;
        let item = &data["addProjectV2ItemById"]["item"];
        ensure!(
            item["content"]["id"] == content && item["project"]["id"] == board.project_id,
            "Unexpected Project item receipt."
        );
        let id = string(item, "id")?;
        let url = item["project"]["url"].as_str().map(str::to_owned);
        if item["fieldValueByName"]["optionId"] == option
            && item["fieldValueByName"]["field"]["id"] == board.status_field_id
        {
            return Ok(Some((id.into(), url)));
        }
        self.guard(Some(task))?;
        let data = self.board_graphql(token,
            "mutation($project:ID!,$item:ID!,$field:ID!,$option:String!,$name:String!){updateProjectV2ItemFieldValue(input:{projectId:$project,itemId:$item,fieldId:$field,value:{singleSelectOptionId:$option}}){projectV2Item{id project{id} fieldValueByName(name:$name){... on ProjectV2ItemFieldSingleSelectValue{optionId field{... on ProjectV2SingleSelectField{id}}}}}}}",
            json!({"project":board.project_id,"item":id,"field":board.status_field_id,"option":option,"name":field_name}))?;
        let updated = &data["updateProjectV2ItemFieldValue"]["projectV2Item"];
        ensure!(
            updated["id"] == id
                && updated["project"]["id"] == board.project_id
                && updated["fieldValueByName"]["optionId"] == option
                && updated["fieldValueByName"]["field"]["id"] == board.status_field_id,
            "Unexpected Project field receipt."
        );
        Ok(Some((id.into(), url)))
    }

    pub(super) fn publish_board(&self, board: &ProjectBoard, binding: &Value) -> Result<Value> {
        let store = &self.rt.store;
        let tasks = store.read(|db| db.project_tasks(board.personal.is_none()))?;
        let writer = match &board.personal {
            Some(personal) => personal.github_user_id,
            None => self
                .writer(AppScope::Projects, binding)
                .context("Missing Projects writer.")?,
        };
        let mut token = None;
        let mut field_name = None;
        let mut confirmed = 0;
        let mut retry_wait = 0;
        let mut failures = Vec::new();
        let mut attempted = 0;
        for (snapshot, last) in tasks {
            let option = board_option(&snapshot, board);
            let desired = digest(&json!([
                board.project_id,
                board.status_field_id,
                option,
                snapshot.issue,
                writer,
                board
                    .personal
                    .as_ref()
                    .map(|personal| &personal.issue_label),
            ]));
            let key = format!("project_board:{}", snapshot.id);
            if last["desired"] == desired {
                if last["state"] == "confirmed" {
                    continue;
                }
                if last["retry_at"].as_i64().is_some_and(|at| at > now()) {
                    retry_wait += i64::from(last["state"] == "pending");
                    continue;
                }
            }
            let Some((_lock, task)) = store.lock_project_task(&snapshot)? else {
                continue;
            };
            let name = match &field_name {
                Some(name) => name,
                None => {
                    token = self.board_personal_token(board, binding)?;
                    field_name.insert(self.load_board_field(board, token.as_deref())?)
                }
            };
            let at = now();
            let mut record = json!({"state":"pending","desired":desired,"attempted_at":at,"project":board.project_id,
                "field":board.status_field_id,"option":option,"issue":task.issue,"revision":task.revision,"writer_id":writer,
                "transport":if token.is_some() {"personal_projects"} else {"projects"}});
            store.set_meta(&key, &record)?;
            match self.update_board_item(&task, board, name, option, token.as_deref()) {
                Ok(Some((item, url))) => {
                    record["project_url"] = json!(url);
                    record["state"] = json!("confirmed");
                    record["item"] = json!(item);
                    confirmed += 1;
                }
                Ok(None) => {
                    record["state"] = json!("waiting_for_eligible_issue");
                    record["retry_at"] = json!(at + 300);
                }
                Err(error) => {
                    let attempts = if last["desired"] == desired {
                        last["attempts"].as_i64().unwrap_or(0)
                    } else {
                        0
                    };
                    record["attempts"] = json!(attempts.saturating_add(1));
                    record["retry_at"] = json!(at + self.retry_delay(attempts.saturating_add(1)));
                    record["error"] = error_report(&error)["error"].clone();
                    failures.push(task.id);
                }
            }
            store.set_meta(&key, &record)?;
            attempted += 1;
            if attempted >= 8 {
                break;
            }
        }
        Ok(json!({"confirmed":confirmed,"deferred":failures,"retry_wait":retry_wait}))
    }
}

fn planning_status(task: &Task) -> &'static str {
    match task.phase.as_str() {
        "plan" | "queued" | "brainstorm_plan" => "Todo",
        "ci" => "In review",
        "blocked" if crate::positive_id(&task.data["pr"]).is_some() => "In review",
        "done" => "Done",
        "cancelled" => "Not planned",
        _ => "In progress",
    }
}

impl Github<'_> {
    /// GitHub Projects mirrors same-owner Issues without a Projects token.
    pub(super) fn publish_project_issue_statuses(
        &self,
        label: &str,
        binding: &Value,
    ) -> Result<Value> {
        let writer = self
            .writer(AppScope::Issues, binding)
            .context("Missing GitHub App for Issue status sync.")?;
        let store = &self.rt.store;
        let tasks = store.read(|db| db.project_tasks(false))?;
        let mut confirmed = 0;
        let mut observed = 0;
        let mut deferred = Vec::new();
        for (snapshot, last) in tasks {
            let desired = planning_status(&snapshot);
            let same = last["transport"] == "issue_status"
                && last["issue"] == json!(snapshot.issue)
                && last["label"] == label
                && last["writer_id"] == writer
                && last["revision"] == snapshot.revision
                && last["status"] == desired;
            let at = now();
            if same
                && (matches!(last["state"].as_str(), Some("confirmed" | "skipped"))
                    || last["retry_at"].as_i64().is_some_and(|retry| retry > at))
            {
                continue;
            }
            let Some((_lock, task)) = store.lock_project_task(&snapshot)? else {
                continue;
            };
            observed += 1;
            let mut receipt = json!({"transport":"issue_status","label":label,"issue":task.issue,
                "revision":task.revision,"status":desired,"writer_id":writer,"attempted_at":at});
            match self.update_project_issue_status(&task, label, desired, writer, binding) {
                Ok(("confirmed", status)) => {
                    receipt["state"] = json!("confirmed");
                    receipt["status_id"] = status;
                    confirmed += 1;
                }
                Ok((state, _)) => {
                    receipt["state"] = json!(state);
                    if state == "waiting_label" {
                        receipt["retry_at"] = json!(at + 300);
                    }
                }
                Err(error) => {
                    let attempts = if same {
                        last["attempts"].as_i64().unwrap_or(0)
                    } else {
                        0
                    };
                    let attempts = attempts.saturating_add(1);
                    receipt["state"] = json!("pending");
                    receipt["attempts"] = json!(attempts);
                    receipt["retry_at"] = json!(at + self.retry_delay(attempts));
                    receipt["error"] = error_report(&error)["error"].clone();
                    deferred.push(task.id.clone());
                }
            }
            store.set_meta(&format!("project_board:{}", task.id), &receipt)?;
            if observed == 8 {
                break;
            }
        }
        Ok(json!({"confirmed":confirmed,"deferred":deferred}))
    }

    fn update_project_issue_status(
        &self,
        task: &Task,
        label: &str,
        desired: &str,
        writer: i64,
        binding: &Value,
    ) -> Result<(&'static str, Value)> {
        let number = task.issue.context("Expected a linked Issue.")?;
        let issue = self.issue(number)?;
        let marker = super::marker_for(binding, task);
        if issue["number"] != number
            || issue["user"]["id"] != writer
            || !issue["pull_request"].is_null()
            || !issue["body"]
                .as_str()
                .is_some_and(|body| body.lines().any(|line| line == marker))
            || (issue["state"] == "closed" && issue["status"]["name"] != desired)
        {
            return Ok(("skipped", Value::Null));
        }
        let labels = issue["labels"]
            .as_array()
            .context("Missing Issue labels.")?;
        if !labels.iter().any(|tag| {
            tag["name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(label))
        }) {
            return Ok(("waiting_label", Value::Null));
        }
        if issue["status"]["name"] == desired {
            return Ok(("confirmed", issue["status"]["id"].clone()));
        }
        ensure!(issue["state"] == "open", "Expected an open task Issue.");
        self.check_issue_claim(task, binding)?;
        self.guard(Some(task))?;
        let receipt = self.write(
            "PATCH",
            &format!("/issues/{number}"),
            &json!({"status":desired}),
        )?;
        ensure!(
            receipt["id"] == issue["id"]
                && receipt["number"] == number
                && receipt["user"]["id"] == writer
                && receipt["status"]["name"] == desired
                && crate::positive_id(&receipt["status"]["id"]).is_some(),
            "GitHub did not confirm the task Issue's planning status."
        );
        Ok(("confirmed", receipt["status"]["id"].clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_projects_use_the_bound_api_token_and_private_board() -> Result<()> {
        use crate::test_support::{assert_error, init_repo, local_runtime, with_tools};
        use std::fs::{self, Permissions};
        use std::os::unix::fs::PermissionsExt;

        let curl = r#"#!/bin/sh
set -eu
config=$(/bin/cat)
case "$config" in
  'header = "Authorization: Bearer test-project-user"'*) ;;
  *) exit 3 ;;
esac
case " $* " in
  *" --request GET "*" --url https://api.github.com/user "*) /bin/cat user.json ;;
  *" --request GET "*" --url https://api.github.com/repos/owner/repo "*) /bin/cat repo.json ;;
  *" --request GET "*" --url https://api.github.com/repos/owner/repo/issues/7 "*)
      printf '{"number":7,"node_id":"issue","state":"open","labels":[{"name":"pi-loop:tracked"}]}' ;;
  *" --request POST "*" --url https://api.github.com/graphql "*)
      case "$config" in
        *addProjectV2ItemById*)
          printf 'add\n' >> writes
          printf '{"data":{"addProjectV2ItemById":{"item":{"id":"item","project":{"id":"board","url":"https://github.com/users/test/projects/1"},"content":{"id":"issue"}}}}}' ;;
        *updateProjectV2ItemFieldValue*)
          printf 'update\n' >> writes
          printf '{"data":{"updateProjectV2ItemFieldValue":{"projectV2Item":{"id":"item","project":{"id":"board"},"fieldValueByName":{"optionId":"todo","field":{"id":"field"}}}}}}' ;;
        *ProjectV2SingleSelectField*) /bin/cat field.json ;;
        *) exit 2 ;;
      esac ;;
  *) exit 2 ;;
esac
printf '\n200'
"#;
        with_tools(
            "github::projects::tests::personal_projects_use_the_bound_api_token_and_private_board",
            &[("curl", curl), ("gh", "#!/bin/sh\nexit 99\n")],
            true,
            |root| {
                init_repo(root)?;
                crate::workspace::git_text(
                    root,
                    &[
                        "remote",
                        "add",
                        "origin",
                        "https://github.com/owner/repo.git",
                    ],
                )?;
                let rt = local_runtime(
                    root,
                    r#"

[project]
allowed_paths=["src/**"]
[checks.test]
argv=["true"]
[github]
repository="owner/repo"
branch="main"
workflow=".github/workflows/ci.yml"
required_job="test"
require_app_writes=true
[github.project_board]
project_id="board"
status_field_id="field"
queued="todo"
active="progress"
review="review"
blocked="progress"
done="done"
cancelled="cancelled"
[github.project_board.personal]
github_user_id=42
issue_label="pi-loop:tracked"
"#,
                )?;
                let gh = Github::new(&rt)?;
                let board = gh.cfg.project_board.as_ref().unwrap();
                assert_eq!(gh.cfg.issue_labels, ["pi-loop:tracked"]);
                let binding =
                    json!({"actor":42,"repository":"owner/repo","repository_id":8,"branch":"main"});
                rt.store.set_meta("binding", &binding)?;
                assert_error(
                    gh.board_personal_token(board, &json!({"actor":43})),
                    "bound GitHub account",
                );
                assert_error(
                    gh.board_personal_token(board, &binding),
                    "Open the personal Projects API token",
                );
                let path = rt.store.directory.join(PROJECTS_TOKEN_FILE);
                fs::write(&path, "test-project-user\n")?;
                fs::set_permissions(&path, Permissions::from_mode(0o644))?;
                assert_error(
                    gh.board_personal_token(board, &binding),
                    "accessible only to its owner",
                );
                fs::set_permissions(&path, Permissions::from_mode(0o600))?;
                fs::write(root.join("user.json"), r#"{"id":43,"type":"User"}"#)?;
                assert_error(
                    gh.board_personal_token(board, &binding),
                    "different account",
                );
                fs::write(root.join("user.json"), r#"{"id":42,"type":"User"}"#)?;
                fs::write(
                    root.join("repo.json"),
                    r#"{"id":9,"full_name":"owner/repo"}"#,
                )?;
                assert_error(
                    gh.board_personal_token(board, &binding),
                    "repository changed",
                );
                fs::write(
                    root.join("repo.json"),
                    r#"{"id":8,"full_name":"owner/repo"}"#,
                )?;
                let token = gh.board_personal_token(board, &binding)?;
                let mut reply = json!({"data":{"node":{"id":"field","name":"Status",
                    "project":{"id":"board","public":true,"closed":false,
                        "owner":{"__typename":"User","databaseId":42}},
                    "options":[{"id":"todo"},{"id":"progress"},{"id":"review"},{"id":"done"},{"id":"cancelled"}]}}});
                fs::write(root.join("field.json"), reply.to_string())?;
                assert_error(
                    gh.load_board_field(board, token.as_deref()),
                    "open private board",
                );
                reply["data"]["node"]["project"]["public"] = json!(false);
                fs::write(root.join("field.json"), reply.to_string())?;
                assert_eq!(gh.load_board_field(board, token.as_deref())?, "Status");

                let task = rt.store.write(|db| {
                    // An unreadable sibling must neither starve the board nor get a receipt.
                    let damaged = db.add_description("Damaged board entry")?;
                    db.attach_issue(&damaged.id, 8, "fixture")?;
                    db.execute("UPDATE tasks SET spec='{' WHERE id=?", [&damaged.id])?;
                    let task = db.add_description("Publish a tracked task")?;
                    db.attach_issue(&task.id, 7, "fixture")
                })?;
                assert_eq!(gh.sync_robots(&binding)?["project"]["confirmed"], 1);
                let receipt = rt.store.meta(&format!("project_board:{}", task.id))?;
                assert_eq!(receipt["writer_id"], 42);
                assert_eq!(receipt["transport"], "personal_projects");
                assert_eq!(receipt["state"], "confirmed");
                assert_eq!(receipt["item"], "item");
                assert_eq!(
                    receipt["project_url"],
                    "https://github.com/users/test/projects/1"
                );
                assert_eq!(receipt["option"], "todo");
                assert_eq!(gh.sync_robots(&binding)?["project"]["confirmed"], 0);
                assert_eq!(fs::read_to_string(root.join("writes"))?, "add\nupdate\n");
                Ok(())
            },
        )
    }

    #[test]
    fn project_batches_skip_damaged_tasks_but_propagate_storage_errors() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        store.write(|db| {
            let broken = db.add_description("Broken board task")?;
            db.attach_issue(&broken.id, 8, "fixture")?;
            let healthy = db.add_description("Active board task")?;
            let healthy = db.attach_issue(&healthy.id, 9, "fixture")?;
            for task in [&broken, &healthy] {
                db.event(
                    "decision_answered",
                    json!({"issue_ack":true}),
                    Some(task),
                    None,
                )?;
            }
            db.execute("UPDATE tasks SET spec='{' WHERE id=?", [&broken.id])?;
            assert!(db.get(&broken.id).is_err());
            let replies = db.pending_issue_replies(1)?;
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0].2.id, healthy.id);
            for include_children in [false, true] {
                assert_eq!(
                    db.project_tasks(include_children)?,
                    [(healthy.clone(), Value::Null)]
                );
            }
            db.execute(
                "ALTER TABLE metadata RENAME COLUMN value TO unavailable",
                [],
            )?;
            assert!(crate::store::is_database_error(
                &db.project_tasks(false).unwrap_err()
            ));
            Ok(())
        })
    }

    #[test]
    fn planning_status_keeps_blocked_delivery_open() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        let mut task = store.write(|db| db.add_description("Publish a tracked fix"))?;
        for (phase, expected) in [
            ("plan", "Todo"),
            ("implement", "In progress"),
            ("ci", "In review"),
            ("blocked", "In progress"),
            ("done", "Done"),
            ("cancelled", "Not planned"),
        ] {
            task.phase = phase.into();
            assert_eq!(planning_status(&task), expected);
        }
        task.phase = "blocked".into();
        task.data["pr"] = json!(7);
        assert_eq!(planning_status(&task), "In review");
        Ok(())
    }
}
