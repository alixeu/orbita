//! Managed Discussion history. Bot-authored markers survive lost mutation responses
//! and let a later editor reply to the same topic without trusting model-supplied IDs.
use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::contract::{EditorComment, MAX_BODY_CHARS, validate_asset_id};
use crate::string;

const FIELDS: &str =
    "id url body discussion { id } replyTo { id } author { ... on Bot { databaseId } }";

#[derive(Debug, Serialize)]
struct Entry {
    #[serde(skip)]
    id: String,
    url: String,
    body: String,
    reply_to: Option<String>,
}

#[derive(Default, Serialize)]
pub(super) struct Threads(BTreeMap<String, Entry>);

type Query<'a> = dyn FnMut(&str, &str, Value) -> Result<Value> + 'a;

/// A review-only update used to replace the entire decision document. Check
/// structural invariants here without matching headings in the user's language.
pub(super) fn check_final(body: &str, reviewed: bool) -> Result<()> {
    let (opening,rest)=body.split_once("<details>").context("Keep the decision visible and include supporting chapters in native <details> disclosures.")?;
    ensure!(
        !opening.trim().is_empty()
            && rest.contains("<summary>")
            && body.matches("<details>").count() == body.matches("</details>").count()
            && body.matches("<summary>").count() == body.matches("</summary>").count(),
        "Provide a visible decision summary and balanced details and summary tags."
    );
    ensure!(
        !reviewed || body.contains("]({{comment:"),
        "Link the recorded review discussion in the main post with [label]({{{{comment:key}}}}). Reuse an existing key if already published."
    );
    Ok(())
}

fn marked(body: &str) -> Option<(&str, &str)> {
    let (text, key) = body
        .trim_end()
        .strip_suffix(" -->")?
        .rsplit_once("\n\n<!-- pi-loop-comment:")?;
    validate_asset_id(key).ok()?;
    Some((key, text))
}

impl Threads {
    fn record(
        &mut self,
        node: &Value,
        discussion: &str,
        bot: i64,
        parent: Option<&str>,
    ) -> Result<Option<String>> {
        if node["author"]["databaseId"] != bot {
            return Ok(None);
        }
        let Some((key, text)) = marked(string(node, "body")?) else {
            return Ok(None);
        };
        let parent_id = parent.map(|k| self.0[k].id.as_str());
        ensure!(
            node["discussion"]["id"] == discussion && node["replyTo"]["id"].as_str() == parent_id,
            "Discussion comment {key} belongs to a different thread."
        );
        let entry = Entry {
            id: string(node, "id")?.to_owned(),
            url: string(node, "url")?.to_owned(),
            body: text.to_owned(),
            reply_to: parent.map(str::to_owned),
        };
        ensure!(
            self.0.insert(key.to_owned(), entry).is_none(),
            "Duplicate published comment key {key}."
        );
        Ok(Some(key.to_owned()))
    }

    fn scan(
        &mut self,
        query: &mut Query<'_>,
        discussion: &str,
        bot: i64,
        parent: Option<&str>,
    ) -> Result<()> {
        let (kind, connection, id, extra) = match parent {
            None => (
                "Discussion",
                "comments",
                discussion,
                "replies(first:1) { totalCount }",
            ),
            Some(key) => ("DiscussionComment", "replies", self.0[key].id.as_str(), ""),
        };
        let request = format!(
            "query EditorThreads($id:ID!,$after:String) {{ node(id:$id) {{ ... on {kind} {{ page:{connection}(first:20,after:$after) {{ nodes {{ {FIELDS} {extra} }} pageInfo {{ hasNextPage endCursor }} }} }} }} }}"
        );
        let mut vars = json!({"id":id,"after":null});
        loop {
            let data = query("EditorThreads", &request, vars.clone())?;
            let page = &data["node"]["page"];
            for node in page["nodes"]
                .as_array()
                .context("Missing Discussion comment page.")?
            {
                if let Some(key) = self.record(node, discussion, bot, parent)?
                    && parent.is_none()
                    && node["replies"]["totalCount"].as_u64().unwrap_or(0) > 0
                {
                    self.scan(query, discussion, bot, Some(&key))?;
                }
            }
            let info = &page["pageInfo"];
            if info["hasNextPage"] == false {
                return Ok(());
            }
            let cursor = string(info, "endCursor")?;
            ensure!(
                vars["after"] != cursor,
                "Discussion pagination did not advance."
            );
            vars["after"] = json!(cursor);
        }
    }

    pub(super) fn load_with(query: &mut Query<'_>, id: &str, bot: i64) -> Result<Self> {
        let mut history = Self::default();
        history.scan(query, id, bot, None)?;
        Ok(history)
    }

    /// Validate the whole batch before writing any part of it. A changed historical
    /// claim requires a new correction, not an edit to the original contribution.
    pub(super) fn plan(&self, comments: &[EditorComment], body: &str) -> Result<String> {
        let mut roots: HashSet<_> = self
            .0
            .iter()
            .filter(|(_, v)| v.reply_to.is_none())
            .map(|(k, _)| k.clone())
            .collect();
        let mut keys: HashSet<_> = self.0.keys().cloned().collect();
        for c in comments {
            let key = c.key();
            if let Some(old) = self.0.get(&key) {
                ensure!(
                    old.body == c.body.trim_end() && old.reply_to == c.reply_to,
                    "Comment {key} already exists with different content. Reference it or use a new correction key."
                );
            }
            if let Some(parent) = &c.reply_to {
                ensure!(
                    roots.contains(parent),
                    "Reply {key} requires an earlier top-level comment key {parent}."
                );
            } else {
                roots.insert(key.clone());
            }
            keys.insert(key);
        }
        resolve(body, |key| {
            ensure!(keys.contains(key), "Unknown Discussion comment key {key}.");
            Ok("#")
        })
    }

    pub(super) fn comment_id(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(|entry| entry.id.as_str())
    }

    pub(super) fn publish(
        &mut self,
        query: &mut Query<'_>,
        discussion: &str,
        bot: i64,
        comments: &[EditorComment],
        body: &str,
    ) -> Result<String> {
        for c in comments {
            let key = c.key();
            if self.0.contains_key(&key) {
                continue;
            }
            let mut input = json!({"discussionId":discussion,"body":c.marked_body()});
            if let Some(parent) = &c.reply_to {
                input["replyToId"] = json!(self.0[parent].id);
            }
            let data = query(
                "AddEditorDiscussionComment",
                "mutation AddEditorDiscussionComment($input:AddDiscussionCommentInput!) {addDiscussionComment(input:$input){comment{id}}}",
                json!({"input":input}),
            )?;
            let id = string(&data["addDiscussionComment"]["comment"], "id")?;
            let check = query(
                "VerifyEditorComment",
                &format!(
                    "query VerifyEditorComment($id:ID!) {{node(id:$id) {{... on DiscussionComment {{ {FIELDS} }} }} }}"
                ),
                json!({"id":id}),
            )?;
            let node = &check["node"];
            ensure!(
                node["id"] == id
                    && node["body"] == c.marked_body()
                    && self
                        .record(node, discussion, bot, c.reply_to.as_deref())?
                        .is_some(),
                "Could not verify Discussion comment {key}."
            );
        }
        resolve(body, |key| {
            self.0
                .get(key)
                .map(|e| e.url.as_str())
                .context("Missing verified comment link.")
        })
    }
}

#[cfg(test)]
mod tests;

fn resolve<'a>(body: &str, lookup: impl Fn(&str) -> Result<&'a str>) -> Result<String> {
    let mut parts = body.split("{{comment:");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (key, rest) = part
            .split_once("}}")
            .context("Unclosed Discussion comment link.")?;
        out.push_str(lookup(key)?);
        out.push_str(rest);
    }
    ensure!(
        out.chars().count() <= MAX_BODY_CHARS,
        "Discussion with comment links exceeds the body limit."
    );
    Ok(out)
}
