//! Live previews and the submission gate inspect the same ordered operations. A preview
//! cannot issue a receipt, advance the candidate version or grant review approval.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Writer, content, repair};
use crate::{brainstorming, settings::digest, string};

pub(in crate::pi) fn tool() -> Value {
    let (files, bytes) = brainstorming::inspection::bundle_limits();
    json!({"name":"inspect_candidate","description":format!("Inspect candidate size, links and tables without submitting. Limit {files} files and {bytes} UTF-8 bytes including paths. Omit arguments for the draft, pass paths for worktree files, path with first_line/last_line for text, or link_kind with offset for paged links."),
        "parameters":{"type":"object","properties":{"include_report":{"type":"boolean"},"offset":{"type":"integer","minimum":0,"description":"Pagination offset for link_kind, starting at 0."},"link_kind":{"type":"string","enum":["broken","inbound","review"],"description":"broken lists candidate broken links, inbound lists newly broken external inbound links, review checks candidate link intent, site routes, unread anchors, and external URLs."},"paths":{"type":"array","uniqueItems":true,"items":{"type":"string","minLength":1},"description":"Optional: candidate worktree file paths written or modified with native tools."},"path":{"type":"string","minLength":1},"first_line":{"type":"integer","minimum":1},"last_line":{"type":"integer","minimum":1}},"additionalProperties":false}})
}

pub(in crate::pi) fn reviewed(context: &Value, op: &Value, tree: &Path) -> Result<Value> {
    ensure!(
        op["name"] == "inspect_candidate",
        "Only read-only inspection is allowed during review."
    );
    let report = &context["untrusted_inspection"];
    let docs = context["untrusted_candidate_documents"]
        .as_array()
        .context("Missing candidate documents.")?;
    ensure!(
        report["documents_digest"] == digest(&context["untrusted_candidate_documents"]),
        "Inspection report does not match the candidate documents."
    );
    browse(
        docs,
        &op["args"],
        || Ok(report.clone()),
        |kind, offset| {
            let ws = super::workspace::Workspace::new(tree, context);
            Ok(ws.inspect_links_page(docs, kind, offset))
        },
    )
}

// A slice or search does not need to read, parse or return the frozen tree.
fn browse(
    docs: &[Value],
    args: &Value,
    inspect: impl FnOnce() -> Result<Value>,
    links_page: impl FnOnce(&str, usize) -> Result<Value>,
) -> Result<Value> {
    let link_kind = args["link_kind"].as_str();
    let path = args.get("path").is_some();
    ensure!(
        link_kind.is_some() || args.get("offset").is_none(),
        "offset is only valid with link_kind."
    );
    ensure!(
        link_kind.is_none() || !path,
        "link_kind cannot be combined with path."
    );
    ensure!(
        path || ["first_line", "last_line"]
            .iter()
            .all(|k| args.get(k).is_none()),
        "Line numbers require path."
    );
    let mut report = if (!path && link_kind.is_none()) || args["include_report"] == true {
        let mut report = inspect()?;
        report["paths"] = json!(docs.iter().map(|d| &d["path"]).collect::<Vec<_>>());
        report
    } else {
        json!({})
    };
    if let Some(kind) = link_kind {
        let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0)).unwrap_or(usize::MAX);
        let page = links_page(kind, offset)?;
        if let (Some(dst), Some(src)) = (report.as_object_mut(), page.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    } else if args.get("path").is_some() {
        report["excerpt"] = excerpt(docs, args)?;
    }
    Ok(report)
}

fn excerpt(docs: &[Value], args: &Value) -> Result<Value> {
    let path = string(args, "path")?;
    let doc = docs
        .iter()
        .find(|d| d["path"] == path)
        .context("Select a file from the saved candidate documents.")?;
    let first = args["first_line"].as_u64().unwrap_or(1);
    let last = args["last_line"]
        .as_u64()
        .unwrap_or(first.saturating_add(19));
    ensure!(
        first > 0 && last >= first && last - first < 100,
        "Read between 1 and 100 lines at a time."
    );
    let lines = string(doc, "text")?
        .split_inclusive('\n')
        .skip(first as usize - 1)
        .take((last - first + 1) as usize);
    let mut quote = String::new();
    let mut count = 0;
    for line in lines {
        if quote.len() + line.len() > 16_000 {
            break;
        }
        quote.push_str(line);
        count += 1;
    }
    ensure!(
        count > 0,
        "Starting line does not exist or single line is too long."
    );
    Ok(
        json!({"path":path,"first_line":first,"last_line":first + count - 1,"quote":quote.trim_end_matches(['\r','\n'])}),
    )
}

pub(super) fn issues(report: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    for error in crate::array_items(&report["path_errors"]).filter_map(Value::as_str) {
        errors.push(error.to_owned());
    }
    if report["broken_link_count"].as_u64().unwrap_or(0) > 0 {
        errors.push(format!(
            "Candidate has {} broken relative link(s); fix them relative to each source file directory. {}",
            report["broken_link_count"], report["broken_links"]
        ));
    }
    errors
}

impl<'a> Writer<'a> {
    pub(super) fn verify_staging(&self) -> Result<()> {
        let usage = if self.task.data["deliverable_intent"]["kind"] == "direct_paths" {
            crate::brainstorming::require_current_direct_grant(self.task)?;
            super::CandidateUse::PreserveStaged
        } else {
            super::CandidateUse::AuthorStaged
        };
        let known = self
            .store
            .read(|db| super::managed_candidate_hashes(db, self.task, usage))?;
        super::checkout::verify_staging(
            self.workspace.tree,
            &brainstorming::staging_root(brainstorming::staging_revision(self.task)),
            &known,
        )
    }
    pub(super) fn original_acceptance(&self, ops: &[Value]) -> Value {
        if self.first_acceptance.is_array() {
            return self.first_acceptance.clone();
        }
        json!(
            ops.iter()
                .filter(|op| op["name"] == "add_acceptance")
                .map(|op| &op["args"])
                .collect::<Vec<_>>()
        )
    }

    pub(super) fn inspect(&self, data: &Value, original: &Value) -> Result<Value> {
        let docs = data["documents"]
            .as_array()
            .context("Save candidate documents first.")?;
        let mut report = self.workspace.inspect(docs);
        report["documents_digest"] = json!(digest(&data["documents"]));
        if original.as_array().is_some_and(|a| !a.is_empty())
            && original != &data["implementation_acceptance"]
        {
            report["acceptance_change"] =
                json!({"original":original,"current":data["implementation_acceptance"]});
        }
        Ok(report)
    }

    pub(in crate::pi) fn preview(
        &self,
        mut actions: Vec<Value>,
        op: Value,
        checkout: &super::checkout::Checkout<'_>,
    ) -> Result<Value> {
        ensure!(
            matches!(
                op["name"].as_str(),
                Some("inspect_candidate" | "request_review")
            ),
            "Invalid candidate operation."
        );
        let explicit_paths = super::checkout::explicit_paths(&op["args"])?;
        let mut live_docs = checkout.collect_docs(explicit_paths.as_deref())?;
        if !live_docs.is_empty() {
            actions.retain(|a| a["name"] != "document");
            live_docs.extend(actions);
            actions = live_docs;
        }
        self.preview_actions(actions, op, explicit_paths.as_deref())
    }

    pub(super) fn preview_actions(
        &self,
        mut actions: Vec<Value>,
        op: Value,
        explicit_paths: Option<&[String]>,
    ) -> Result<Value> {
        let submit = string(&op, "name")? == "request_review";
        let original = self.original_acceptance(&actions);
        if submit {
            actions.push(op.clone());
        }
        repair::resolve_with_paths(&mut actions, self.previous.as_ref(), submit, explicit_paths)?;
        let data = content(&actions);
        let docs = data["documents"]
            .as_array()
            .context("Save candidate documents first.")?;
        if !submit {
            return browse(
                docs,
                &op["args"],
                || self.inspect(&data, &original),
                |kind, offset| Ok(self.workspace.inspect_links_page(docs, kind, offset)),
            );
        }
        let report = self.inspect(&data, &original)?;
        let errors = issues(&report);
        ensure!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(report)
    }
}
