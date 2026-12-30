use super::{Github, robots::error_report};
use crate::{
    positive_id,
    store::{GithubWork, Task, TaskMode},
    string, workflow,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn eligible(issue: &Value, label: &str) -> bool {
    issue["state"] == "open"
        && issue["pull_request"].is_null()
        && issue["assignees"].as_array().is_some_and(Vec::is_empty)
        && issue["labels"].as_array().is_some_and(|labels| {
            labels.iter().any(|l| {
                l["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(label))
            })
        })
}

fn request(body: &Value) -> Option<(TaskMode, Value)> {
    let (verb, text) = body.as_str()?.trim().split_once(char::is_whitespace)?;
    let mode = match verb {
        "/plan" | "/pi-plan" => TaskMode::Brainstorming,
        "/pi-run" => TaskMode::Development,
        _ => return None,
    };
    Some((mode, mode.spec_from_text(text.trim()).ok()?))
}

fn command(comment: &Value, operators: &[i64]) -> Option<(TaskMode, Value)> {
    let actor = positive_id(&comment["user"]["id"])?;
    if comment["user"]["type"] != "User"
        || !operators.contains(&actor)
        || !comment["created_at"].is_string()
        || comment["created_at"] != comment["updated_at"]
    {
        return None;
    }
    request(&comment["body"])
}

fn plan_command(message: &Value, operators: &[i64]) -> Option<(i64, Value, String)> {
    let actor = positive_id(&message["author"]["databaseId"])?;
    if !operators.contains(&actor)
        || message["author"]["__typename"] != "User"
        || message.get("lastEditedAt") != Some(&Value::Null)
    {
        return None;
    }
    let (TaskMode::Brainstorming, spec) = request(&message["body"])? else {
        return None;
    };
    Some((actor, spec, message["id"].as_str()?.to_owned()))
}

#[test]
fn discussion_commands_only_accept_unedited_operator_plans() {
    let mut message =
        json!({"id":"D","author":{"databaseId":7,"__typename":"User"},"lastEditedAt":null});
    for verb in ["/plan", "/pi-plan", "/pi-run"] {
        message["body"] = json!(format!("{verb} Check the import"));
        let mode = request(&message["body"]).unwrap().0;
        assert_eq!(mode.is_development(), verb == "/pi-run");
        assert_eq!(plan_command(&message, &[7]).is_some(), verb != "/pi-run");
        assert!(plan_command(&message, &[8]).is_none());
    }
    message["body"] = json!("/plan Edited");
    message["lastEditedAt"] = json!("2026-01-01T00:00:00Z");
    assert!(plan_command(&message, &[7]).is_none());
}

impl Github<'_> {
    pub(super) fn command_workflow(&self, mode: TaskMode) -> Result<Option<Value>> {
        self.rt.bound_workflow(match mode {
            TaskMode::Development => "github_run",
            TaskMode::Brainstorming => "github_plan",
        })
    }

    pub(super) fn admit_command(
        &self,
        spec: &Value,
        work: GithubWork<'_>,
        origin: Value,
    ) -> Result<Option<(Task, bool)>> {
        let mode = match work {
            GithubWork::Issue(_, mode) => mode,
            GithubWork::Discussion => TaskMode::Brainstorming,
            GithubWork::SecurityProposal(_) => TaskMode::Development,
        };
        // Trigger bindings can change during remote verification without changing policy.
        let Some(snapshot) = self.command_workflow(mode)? else {
            return Ok(None);
        };
        workflow::validate_for_task(&snapshot, mode, &self.rt.settings)?;
        self.guard(None)?;
        self.rt
            .store
            .write(|db| db.admit_github_command(spec, work, origin, &snapshot))
            .map(Some)
    }

    pub(super) fn dispatch_issues(&self, binding: &Value, label: &str) -> Result<Value> {
        // A comment can select a configured trigger, never a workflow path.
        let run = self.command_workflow(TaskMode::Development)?.is_some();
        let plan = self.command_workflow(TaskMode::Brainstorming)?.is_some();
        if !run && !plan {
            return Ok(json!({"admitted":[]}));
        }
        let encoded: String = form_urlencoded::byte_serialize(label.as_bytes()).collect();
        let cursor = format!("dispatch_page:{}:{label}", binding["repository_id"]);
        let page = self.rt.store.meta(&cursor)?.as_u64().unwrap_or(1);
        let route = format!(
            "/issues?state=open&labels={encoded}&sort=created&direction=asc&per_page=25&page={page}"
        );
        let page_data = self.get(&route)?;
        let issues = page_data
            .as_array()
            .context("Missing dispatch Issues page.")?;
        let mut admitted = Vec::new();
        for issue in issues {
            if !eligible(issue, label) {
                continue;
            }
            let number = positive_id(&issue["number"]).context("Missing dispatch issue number.")?;
            if self.rt.store.read(|db| db.issue_task_id(number))?.is_some() {
                continue;
            }
            for comment in self.list(
                &format!("/issues/{number}/comments?per_page=100"),
                "dispatch comments",
            )? {
                let Some((mode, spec)) = command(&comment, &self.cfg.operators) else {
                    continue;
                };
                // Another comment on this Issue may have a bound trigger.
                if (mode.is_development() && (!run || self.rt.settings.brainstorming_only))
                    || (mode == TaskMode::Brainstorming && !plan)
                {
                    continue;
                }
                let id = positive_id(&comment["id"]).context("Missing command ID.")?;
                let current = self.issue(number)?;
                if current["id"] != issue["id"] || !eligible(&current, label) {
                    break;
                }
                // A mutable GitHub comment only authorizes the exact command observed at admission.
                let verified = self.graphql_data(
                    "query($id:ID!){node(id:$id){... on IssueComment{id body lastEditedAt author{__typename ... on User{databaseId}} issue{number repository{databaseId}}}}}",
                    json!({"id":string(&comment,"node_id")?}))?;
                let latest = &verified["node"];
                if latest["id"] != comment["node_id"]
                    || latest["body"] != comment["body"]
                    || latest.get("lastEditedAt") != Some(&Value::Null)
                    || latest["author"]["__typename"] != "User"
                    || latest["author"]["databaseId"] != comment["user"]["id"]
                    || latest["issue"]["number"] != number
                    || latest["issue"]["repository"]["databaseId"] != binding["repository_id"]
                {
                    continue;
                }
                let origin = json!({"repository_id":binding["repository_id"],"kind":"issue","number":number,"comment_id":id,
                    "operator_id":comment["user"]["id"],"label":label,"writer_id":self.issue_actor(binding)});
                let Some((task, created)) =
                    self.admit_command(&spec, GithubWork::Issue(number, mode), origin)?
                else {
                    continue;
                };
                if created {
                    admitted.push(task.id);
                }
                break;
            }
        }
        self.rt.store.set_meta(
            &cursor,
            &json!(if issues.len() == 25 { page + 1 } else { 1 }),
        )?;
        Ok(json!({"admitted":admitted}))
    }

    pub(super) fn dispatch_discussions(&self, binding: &Value, category: &str) -> Result<Value> {
        if self.command_workflow(TaskMode::Brainstorming)?.is_none() {
            return Ok(json!({"admitted":[],"deferred":[],"more":false}));
        }
        let (owner, name) = self
            .cfg
            .repository
            .split_once('/')
            .context("Expected owner/repository.")?;
        let key = format!("plan_cursor:{}:{category}", binding["repository_id"]);
        let page = self.graphql_data(
            "query($owner:String!,$name:String!,$category:ID!,$after:String){repository(owner:$owner,name:$name){databaseId discussions(first:25,categoryId:$category,after:$after,orderBy:{field:CREATED_AT,direction:ASC}){nodes{id number body closed locked lastEditedAt comments(first:1){totalCount} category{id} author{__typename ... on User{databaseId}}} pageInfo{hasNextPage endCursor}}}}",
            json!({"owner":owner,"name":name,"category":category,"after":self.rt.store.meta(&key)?}))?;
        let repo = &page["repository"];
        ensure!(
            repo["databaseId"] == binding["repository_id"],
            "Unexpected repository for Discussion command."
        );
        let connection = &repo["discussions"];
        let nodes = connection["nodes"]
            .as_array()
            .context("Missing Discussion list.")?;
        let mut admitted = Vec::new();
        let mut deferred = Vec::new();
        self.guard(None)?;
        for topic in nodes {
            if topic["closed"] != false
                || topic["locked"] != false
                || topic["category"]["id"] != category
            {
                continue;
            }
            let mut request = plan_command(topic, &self.cfg.operators);
            if request.is_none() && topic["comments"]["totalCount"].as_u64().unwrap_or(0) > 0 {
                request = self.find_discussion_comment(string(topic, "id")?, |c| {
                    Ok(plan_command(c, &self.cfg.operators))
                })?;
            }
            let Some((actor, spec, request_id)) = request else {
                continue;
            };
            let number = positive_id(&topic["number"]).context("Expected Discussion number.")?;
            let origin = json!({"repository_id":binding["repository_id"],"kind":"discussion","number":number,
                "node_id":topic["id"],"request_node_id":request_id,"operator_id":actor,"category_id":category});
            let Some((task, created)) =
                self.admit_command(&spec, GithubWork::Discussion, origin)?
            else {
                return Ok(json!({"admitted":admitted,"deferred":deferred,"more":false}));
            };
            if created {
                admitted.push(task.id.clone());
            }
            match self.discussion_receipt(&task, binding, string(topic, "id")?) {
                Ok(receipt) if !receipt.is_null() => {}
                Ok(_) => deferred.push(json!({"task":task.id,"state":"unconfirmed"})),
                Err(error) => {
                    deferred.push(json!({"task":task.id,"error":error_report(&error)["error"]}))
                }
            }
        }
        let info = &connection["pageInfo"];
        let after = if info["hasNextPage"]
            .as_bool()
            .context("Missing Discussion page info.")?
        {
            json!(string(info, "endCursor")?)
        } else {
            Value::Null
        };
        self.rt.store.set_meta(&key, &after)?;
        Ok(json!({"admitted":admitted,"deferred":deferred,"more": !after.is_null()}))
    }

    fn discussion_receipt(&self, task: &Task, binding: &Value, node: &str) -> Result<Value> {
        let key = format!("{}:discussion-dispatch", task.id);
        let actor = self
            .writer(super::AppScope::Discussions, binding)
            .context("Missing Discussion writer.")?;
        self.write_token(super::AppScope::Discussions)?;
        let body = format!(
            "orbita 已登记研究议题 `{}`。\n\n<!-- pi-loop:dispatch:{}:{} -->",
            task.id, binding["repository_id"], task.id
        );
        let receipt = |comment: &Value| -> Result<Value> {
            ensure!(
                comment["body"] == body
                    && comment["author"]["databaseId"] == actor
                    && comment["discussion"]["id"] == node,
                "Unexpected Discussion dispatch receipt."
            );
            Ok(json!({"id":string(comment,"id")?,"discussion":node,"actor":actor}))
        };
        self.effect(
            &key, task, false,
            || {
                let matched = self.find_discussion_comment(node, |comment| {
                    if comment["body"] == body && comment["author"]["databaseId"] == actor {
                        return receipt(comment).map(Some);
                    }
                    Ok(None)
                })?;
                Ok(matched.unwrap_or(Value::Null))
            },
            || {
                let data = self.graphql_with_writer(
                    super::AppScope::Discussions,
                    "mutation($id:ID!,$body:String!){addDiscussionComment(input:{discussionId:$id,body:$body}){comment{id body discussion{id} author{... on User{databaseId} ... on Bot{databaseId}}}}}",
                    json!({"id":node,"body":body}))?;
                receipt(&data["addDiscussionComment"]["comment"])
            }
        )
    }

    fn find_discussion_comment<T>(
        &self,
        node: &str,
        mut select: impl FnMut(&Value) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut after = Value::Null;
        loop {
            let data = self.graphql_data(
                "query($id:ID!,$after:String){node(id:$id){... on Discussion{comments(first:100,after:$after){nodes{id body lastEditedAt discussion{id} author{__typename ... on User{databaseId} ... on Bot{databaseId}}} pageInfo{hasNextPage endCursor}}}}}",
                json!({"id":node,"after":after}))?;
            let conn = &data["node"]["comments"];
            for comment in conn["nodes"]
                .as_array()
                .context("Missing Discussion comments.")?
            {
                if comment["discussion"]["id"] == node
                    && let Some(found) = select(comment)?
                {
                    return Ok(Some(found));
                }
            }
            let page = &conn["pageInfo"];
            if !page["hasNextPage"]
                .as_bool()
                .context("Missing comments page info.")?
            {
                return Ok(None);
            }
            let next = string(page, "endCursor")?;
            ensure!(after != next, "Repeated Discussion comments cursor.");
            after = json!(next);
        }
    }
}
