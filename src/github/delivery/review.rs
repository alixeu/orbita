//! Public, commit-bound PR review. Keep the model's verdict durable before publishing it.
use super::*;
use crate::engine::current_receipt;
use crate::github::short_issue;
use crate::{id, redact};
use std::collections::HashSet;

pub(super) fn approved(task: &Task, policy: &str) -> bool {
    let review = &task.data["pr_review"];
    current_receipt(task, review, policy)
        && positive(&review["pr"]).is_some()
        && review["pr"] == task.data["pr"]
        && positive(&review["review_id"]).is_some()
        && review["verdict"] == "approve"
}

fn public_text(value: &Value) -> Result<String> {
    Ok(short_issue(&redact(
        value.as_str().context("缺少公开审查意见")?,
    )))
}

// The numbered anchors come from GitHub's PR patch, including deletions on the LEFT side.
fn numbered_parts(files: &[Value], budget: usize) -> Result<Vec<(String, Vec<Value>)>> {
    use std::fmt::Write;
    // Keep source positions across partition boundaries. Only the model's
    // bracketed anchor indices restart at 1 for each request.
    let mut lines = Vec::new();
    for file in files {
        let path = string(file, "filename")?;
        let status = string(file, "status")?;
        let patch = file["patch"].as_str().unwrap_or("");
        lines.push((path, status, None));
        lines.extend(
            patch
                .split_inclusive('\n')
                .map(|line| (path, status, Some(line))),
        );
        if patch.is_empty() {
            lines.push((path, status, Some("")));
        }
    }
    let costs = lines
        .iter()
        .map(|(path, _, line)| line.unwrap_or(path).chars().count());
    let ranges = crate::engine::review::ranges(costs, budget).with_context(|| {
        format!(
            "PR 单行或路径超出 {budget} 字符的审查上限，请缩小改动或调整 run.review_diff_limit。"
        )
    })?;
    let mut parts = Vec::new();
    let (mut left, mut right) = (0_u64, 0_u64);
    let mut header = None;
    for range in ranges {
        let mut diff = String::new();
        let mut anchors = Vec::new();
        for &(path, status, line) in &lines[range] {
            let continued = diff.is_empty() && line.is_some();
            if line.is_none() || continued {
                writeln!(diff, "\n{} ({status})", json!(path))?;
            }
            let Some(line) = line else {
                (left, right) = (0, 0);
                header = None;
                continue;
            };
            if line.is_empty() {
                writeln!(diff, "GitHub 未提供文本差异，请结合提交中的文件核验。")?;
                continue;
            }
            let line = line.strip_suffix('\n').unwrap_or(line);
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(hunk) = line.strip_prefix("@@ -") {
                let (old, rest) = hunk.split_once(" +").context("无效的 PR 差异块")?;
                let (new, _) = rest.split_once(" @@").context("缺少差异块结束标志")?;
                let first = |range: &str| range.split(',').next().unwrap_or("").parse::<u64>();
                left = first(old)?;
                right = first(new)?;
                header = Some(redact(line));
            } else {
                if continued && let Some(hunk) = &header {
                    writeln!(diff, "{hunk} (续，LEFT {left}，RIGHT {right})")?;
                }
                if line.starts_with(['+', '-']) {
                    let (side, number) = if line.starts_with('+') {
                        ("RIGHT", &mut right)
                    } else {
                        ("LEFT", &mut left)
                    };
                    ensure!(*number > 0, "改动行缺少有效行号");
                    anchors.push(json!({"path":path,"side":side,"line":*number}));
                    *number = number.checked_add(1).context("无效的 PR 改动行号")?;
                    write!(diff, "[{}] ", anchors.len())?;
                } else if line.starts_with(' ') {
                    left = left.checked_add(1).context("无效的 PR 原始行号")?;
                    right = right.checked_add(1).context("无效的 PR 新行号")?;
                }
            }
            writeln!(diff, "{}", redact(line))?;
        }
        parts.push((diff, anchors));
    }
    Ok(parts)
}

const THREADS: &str = r#"query($owner:String!, $repo:String!, $pr:Int!, $after:String) {
 repository(owner:$owner,name:$repo) {pullRequest(number:$pr) {
 headRefOid baseRefOid reviewThreads(first:100,after:$after) {
 pageInfo {hasNextPage endCursor} nodes {id isResolved path originalLine comments(first:1) {
 nodes {body author {... on User {databaseId} ... on Bot {databaseId}}} } } } } } }"#;
const RESOLVE: &str =
    r#"mutation($id:ID!) {resolveReviewThread(input:{threadId:$id}) {thread {id isResolved}}}"#;

impl Delivery<'_> {
    fn open_problems(&self, task: &Task) -> Result<Vec<Value>> {
        let (owner, repo) = self
            .gh
            .cfg
            .repository
            .split_once('/')
            .context("缺少仓库名称")?;
        let writer = self
            .gh
            .writer(AppScope::Pulls, self.binding)
            .context("Missing PR review writer.")?;
        let marker = format!("<!-- pi-loop:finding:{} -->", task.id);
        let mut after = Value::Null;
        let mut seen = HashSet::new();
        let mut open = Vec::new();
        loop {
            let data = self.gh.graphql_data(
                THREADS,
                json!({"owner":owner,"repo":repo,"pr":task.data["pr"],"after":after}),
            )?;
            let pull = &data["repository"]["pullRequest"];
            ensure!(
                pull["headRefOid"] == task.data["candidate"]
                    && pull["baseRefOid"] == task.data["base"],
                "PR 基线或提交已变更，等待重新核验"
            );
            let page = &pull["reviewThreads"];
            for thread in page["nodes"].as_array().context("缺少 PR 讨论列表")? {
                let root = &thread["comments"]["nodes"][0];
                if thread["isResolved"] == false
                    && positive(&root["author"]["databaseId"]) == Some(writer)
                    && let Some(body) = root["body"]
                        .as_str()
                        .and_then(|body| body.strip_suffix(&marker))
                {
                    open.push(json!({"id":string(thread,"id")?, "path":thread["path"], "original_line":thread["originalLine"], "body":redact(body.trim())}));
                }
            }
            if !page["pageInfo"]["hasNextPage"]
                .as_bool()
                .context("缺少讨论分页状态")?
            {
                open.sort_unstable_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                return Ok(open);
            }
            let cursor = string(&page["pageInfo"], "endCursor")?;
            ensure!(seen.insert(cursor.to_owned()), "讨论分页游标重复");
            after = json!(cursor);
        }
    }

    fn inspect_pr(&self, task: &Task, pull: &Value, identity: &Value) -> Result<Value> {
        let rt = self.gh.rt;
        let pr = task.data["pr"].as_i64().context("缺少 PR 号")?;
        let head = string(identity, "head")?;
        let files = self
            .gh
            .list(&format!("/pulls/{pr}/files?per_page=100"), "PR file")?;
        ensure!(
            pull["changed_files"].as_u64() == Some(files.len() as u64) && !files.is_empty(),
            "GitHub 未返回全部变更文件"
        );
        let open = self.open_problems(task)?;
        let problems_digest = crate::settings::digest(&json!(open));
        let context = patch(
            &json!({"spec":task.spec,"plan":task.data["plan"],"pr":pr,"base":identity["base"],"head":head,
            "allowed":task.data["allowed"],"checks":crate::engine::review_checks(&task.data["validation"], &rt.settings)?,
            "approved_design":task.data["approved_design"],"operator_guidance":crate::interaction::visible_guidance(&task.data, "")}),
            task.decision_context(),
        );
        let groups = numbered_parts(&files, rt.settings.review_diff_limit)?;
        let tree = rt.task_worktree(task, head)?;
        crate::workspace::verify_frozen(tree.as_ref(), head)?;
        let mut inline = Vec::new();
        let mut feedback = Vec::new();
        let mut parts = Vec::new();
        let mut report = None;
        for (index, (diff, anchors)) in groups.iter().enumerate() {
            let scope = (groups.len() > 1).then(|| json!({"index":index+1,"total":groups.len()}));
            let part_open = if scope.is_some() {
                &[][..]
            } else {
                open.as_slice()
            };
            let input = patch(
                &context,
                json!({"untrusted_pr_diff":diff,"anchor_count":anchors.len(),
                "open_problems":part_open,"review_scope":scope}),
            );
            let inspected = rt.ask("pr_review", tree.as_ref(), &id(), &input, Some(task))?;
            self.collect_pr_comments(task, &inspected.result, anchors, &mut inline, &mut feedback)?;
            let approved = inspected.result["status"] == "approve";
            parts.push(json!({"summary":inspected.result["summary"],"agent":inspected.receipt()}));
            report = Some(inspected);
            if !approved {
                break;
            }
        }
        let mut report = report.context("缺少 PR 审查结果")?;
        if groups.len() > 1 && report.result["status"] == "approve" {
            let input = patch(
                &context,
                json!({"anchor_count":0,"open_problems":open,
                "review_scope":{"integration":true},"untrusted_partition_reviews":parts}),
            );
            report = rt.ask("pr_review", tree.as_ref(), &id(), &input, Some(task))?;
        }
        let result = &report.result;
        for thread in open {
            if !result["resolved"]
                .as_array()
                .context("缺少复核结果")?
                .contains(&thread["id"])
            {
                feedback.push(thread);
            }
        }
        // Keep required findings first if many sections submit comments.
        inline.sort_by_key(|comment| {
            !comment["body"]
                .as_str()
                .is_some_and(|body| body.starts_with("**需修复**"))
        });
        inline.truncate(100);
        Ok(patch(
            identity,
            json!({"verdict":result["status"],"summary":public_text(&result["summary"])? ,
            "problems_digest":problems_digest,"inline":inline,"feedback":feedback,"resolved":result["resolved"],"agent":report.receipt(),"parts":parts}),
        ))
    }

    fn collect_pr_comments(
        &self,
        task: &Task,
        result: &Value,
        anchors: &[Value],
        inline: &mut Vec<Value>,
        feedback: &mut Vec<Value>,
    ) -> Result<()> {
        for comment in result["comments"].as_array().context("缺少行评论")? {
            let anchor = comment["anchor"]
                .as_u64()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| anchors.get(i as usize))
                .context("无效的评论位置")?;
            let text = public_text(&comment["body"])?;
            let body = match comment["kind"].as_str() {
                Some("problem") => {
                    feedback.push(patch(anchor, json!({"body":text})));
                    format!("**需修复**　{text}\n\n<!-- pi-loop:finding:{} -->", task.id)
                }
                Some("risk") => format!("**潜在风险**　{text}"),
                Some("verified") => format!("**已核验**　{text}"),
                _ => bail!("未知的行评论类别"),
            };
            inline.push(patch(anchor, json!({"body":body})));
        }
        Ok(())
    }

    pub(super) fn review_pull(&self, task: &Task, pull: &Value) -> Result<()> {
        let gh = self.gh;
        let rt = gh.rt;
        let head = string(&task.data, "candidate")?;
        let pr = positive(&task.data["pr"]).context("缺少 PR 号")?;
        ensure!(
            pull["state"] == "open"
                && pull["head"]["sha"] == head
                && task.data["published"] == head,
            "PR 审查必须针对已发布的当前候选提交"
        );
        let identity = json!({"head":head, "base":task.data["base"],"policy":rt.settings.policy,"revision":task.revision,"pr":pr});
        let draft = &task.data["pr_review_draft"];
        if !current_receipt(task, draft, &rt.settings.policy) || draft["pr"] != pr {
            let Some(_permit) = rt.work_permit()? else {
                return Ok(());
            };
            let draft = self.inspect_pr(task, pull, &identity)?;
            self.check_review_target(task, pr, head)?;
            self.transition(
                task,
                &task.phase,
                "pr_review_recorded",
                json!({"pr_review_draft":draft}),
                identity,
            )?;
            return Ok(());
        }
        self.check_review_target(task, pr, head)?;
        let stamp = crate::settings::digest(draft);
        let key = format!("{}:pr-review:{stamp}", task.id);
        // Reconcile uncertain writes before inspecting changed threads. A
        // rejection itself creates new threads which must not cause a repost.
        if rt.store.effect(&key)?.0.is_none() {
            let open = self.open_problems(task)?;
            if draft["problems_digest"] != crate::settings::digest(&json!(open)) {
                return self.withdraw_draft(task);
            }
        }
        let marker = format!("<!-- pi-loop:review:{}:{stamp} -->", task.id);
        let route = format!("/pulls/{pr}/reviews");
        let actor = gh
            .writer(AppScope::Pulls, self.binding)
            .context("缺少 PR 审查发布账号")?;
        gh.write_token(AppScope::Pulls)?;
        let receipt = |review: &Value| -> Result<Value> {
            ensure!(
                positive(&review["id"]).is_some()
                    && review["user"]["id"] == actor
                    && review["commit_id"] == head
                    && review["state"] == "COMMENTED"
                    && review["body"]
                        .as_str()
                        .is_some_and(|body| body.lines().last() == Some(&marker)),
                "GitHub 审查回执与本次提交不匹配"
            );
            Ok(json!({"id":review["id"]}))
        };
        let posted = gh.effect(
            &key,
            task,
            false,
            || {
                let reviews = gh.list(&format!("{route}?per_page=100"), "PR review")?;
                match reviews.iter().find(|r| {
                    r["user"]["id"] == actor
                        && r["body"]
                            .as_str()
                            .is_some_and(|b| b.lines().last() == Some(&marker))
                }) {
                    Some(review) => receipt(review),
                    None => Ok(Value::Null),
                }
            },
            || {
                let verdict = if draft["verdict"] == "approve" {
                    "通过"
                } else {
                    "需修复"
                };
                let summary = string(draft, "summary")?;
                let body = format!("**PR 审查 · {verdict}**\n\n{summary}\n\n{marker}");
                let mut payload = json!({"event":"COMMENT", "commit_id":head, "body":body});
                if draft["inline"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                {
                    payload["comments"] = draft["inline"].clone();
                }
                self.guard_delivery(task)?;
                receipt(&gh.write("POST", &route, &payload)?)
            },
        )?;
        if posted.is_null() {
            return Ok(());
        }
        let open = self.open_problems(task)?;
        if draft["verdict"] == "approve"
            && draft["problems_digest"] != crate::settings::digest(&json!(open))
        {
            return self.withdraw_draft(task);
        }
        for thread in &open {
            if draft["resolved"]
                .as_array()
                .context("缺少已复核讨论")?
                .contains(&thread["id"])
            {
                gh.guard(Some(task))?;
                self.guard_delivery(task)?;
                let reply =
                    gh.graphql_with_writer(AppScope::Pulls, RESOLVE, json!({"id":thread["id"]}))?;
                let resolved = &reply["resolveReviewThread"]["thread"];
                ensure!(
                    resolved["id"] == thread["id"] && resolved["isResolved"] == true,
                    "GitHub 未确认讨论已解决"
                );
            } else if draft["verdict"] == "approve" {
                // A previously resolved problem was reopened while the report was being published.
                return self.withdraw_draft(task);
            }
        }
        self.check_review_target(task, pr, head)?;
        let record = patch(
            &identity,
            json!({"verdict":draft["verdict"],"review_id":posted["id"],"writer_id":actor,"agent":draft["agent"]}),
        );
        if draft["verdict"] == "reject" {
            let failure =
                json!({"kind":"pr_review","summary":draft["summary"],"findings":draft["feedback"]});
            self.update(task, |db| {
                repair(
                    db,
                    task,
                    &rt.settings,
                    failure,
                    "pr_review_rejected",
                    None,
                    json!({"pr":pr,"pr_review":record}),
                )
            })?;
        } else {
            self.transition(
                task,
                "ci",
                "pr_review_approved",
                json!({"pr_review":record,"block":null}),
                identity,
            )?;
        }
        Ok(())
    }

    fn withdraw_draft(&self, task: &Task) -> Result<()> {
        self.transition(
            task,
            &task.phase,
            "pr_review_invalidated",
            json!({"pr_review_draft":null}),
            json!({"reason":"open_problems_changed"}),
        )?;
        Ok(())
    }

    pub(super) fn reopened_problems(&self, task: &Task) -> Result<bool> {
        let open = self.open_problems(task)?;
        if open.is_empty() {
            return Ok(false);
        }
        let failure = json!({"kind":"pr_review","summary":"先前的问题讨论已重新打开，请修复并重新审查。","findings":open});
        self.update(task, |db| {
            repair(
                db,
                task,
                &self.gh.rt.settings,
                failure,
                "pr_review_rejected",
                None,
                json!({"pr":task.data["pr"]}),
            )
        })?;
        Ok(true)
    }

    fn check_review_target(&self, task: &Task, pr: i64, head: &str) -> Result<()> {
        let fresh = self.pull(task, &json!(pr))?;
        ensure!(
            fresh["state"] == "open"
                && fresh["head"]["sha"] == head
                && fresh["base"]["sha"] == task.data["base"],
            "PR 或基线已变更，等待重新核验"
        );
        self.gh.guard(Some(task))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_use_the_correct_side_and_reset_at_each_hunk() -> Result<()> {
        let files = [
            json!({"filename":"文档.md","status":"modified","patch":"@@ -3,2 +6,2 @@\n text\n-before\n+after\n@@ -10 +13,0 @@\n-old\n\\ No newline at end of file"}),
            json!({"filename":"binary.png","status":"added"}),
        ];
        let (text, anchors) = numbered_parts(&files, 1000)?.remove(0);
        assert!(text.contains("[1] -before") && text.contains("[2] +after"));
        assert_eq!(anchors,json!([{"path":"文档.md","side":"LEFT","line":4},{"path":"文档.md","side":"RIGHT","line":7},{"path":"文档.md","side":"LEFT","line":10}]).as_array().unwrap().as_slice());
        assert!(numbered_parts(&files, 8).is_err());
        let parts = numbered_parts(&files[..1], 28)?;
        assert!(parts.len() > 1);
        let mut observed = Vec::new();
        for (diff, anchors) in parts {
            assert!(diff.contains("文档.md"));
            if !anchors.is_empty() {
                assert!(diff.contains("[1] ") && diff.contains("@@ -"));
            }
            observed.extend(anchors);
        }
        assert_eq!(observed, anchors);
        Ok(())
    }
}
