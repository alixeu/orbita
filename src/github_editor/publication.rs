//! Controlled Rust publisher for GitHub Discussions and Issues.
//!
//! Only this module performs remote GitHub writes on behalf of `github_editor`.
//! All network calls run strictly outside SQLite transactions, and every
//! remote mutation is read back and verified before recording a receipt in
//! `github_publications`.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::contract::{
    PublicationSubmission, PublicationTarget, publication_digest, validate_submission,
};
use super::discussion::Threads;
use super::journal;
use super::remote::{self, GitHubIo, Identity, RemoteObject};
use super::verification::{
    verify_remote_discussion, verify_remote_issue, verify_task_version_current,
};
use crate::github::discussions as gh_app;
use crate::store::{NewPublication, Publication, Task};
use crate::{Runtime, now, string};

const DISCUSSION_FIELDS: &str =
    "id url number title body repository { nameWithOwner } category { id }";

#[derive(Debug, Clone)]
pub(crate) struct PublishedReceipt {
    pub publication: Publication,
    pub reused_remote: bool,
}

struct LiveGitHub<'a> {
    rt: &'a Runtime,
    repository: &'a str,
    discussion_token: Option<String>,
    issue_token: Option<String>,
}

impl<'a> LiveGitHub<'a> {
    fn new(rt: &'a Runtime, repository: &'a str) -> Self {
        Self {
            rt,
            repository,
            discussion_token: None,
            issue_token: None,
        }
    }
}

impl GitHubIo for LiveGitHub<'_> {
    fn bot_id(&self) -> Result<i64> {
        Ok(self
            .rt
            .settings
            .issue_app
            .as_ref()
            .context("Missing GitHub App.")?
            .bot_id)
    }

    fn graphql(&mut self, operation: &str, query: &str, variables: Value) -> Result<Value> {
        let token = match &self.discussion_token {
            Some(token) => token,
            None => self.discussion_token.insert(gh_app::installation_token(
                self.rt,
                self.repository,
                "discussions",
            )?),
        };
        gh_app::graphql(self.rt, token, operation, query, variables)
    }

    fn rest(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let token = match &self.issue_token {
            Some(token) => token,
            None => self.issue_token.insert(gh_app::installation_token(
                self.rt,
                self.repository,
                "issues",
            )?),
        };
        gh_app::request(self.rt, method, path, token, body)
    }
}

/// Return a verified URL when the current digest is already published, or when
/// an uncertain remote write can be adopted without writing again.
/// `Err` means the lookup itself is uncertain: do not run another write.
pub(crate) fn reconcile_before_editor(rt: &Runtime, task: &Task) -> Result<Option<String>> {
    crate::workflow::publication::require_destination(rt, task)?;
    let version = super::context::current_source_version(task);
    let digest = rt
        .store
        .read(|db| Ok(super::context::source(db, task)?.digest))?;
    let target = super::context::recommended_target(task);
    if let Some(url) = verified_url(rt, task, target.as_str(), version, &digest)? {
        return Ok(Some(url));
    }

    let repo = rt
        .settings
        .github_editor
        .repository()
        .context("Set github_editor.repository.")?;
    let mut live = LiveGitHub::new(rt, repo);
    adopt_matching_remote(rt, task, repo, target, version, &digest, &mut live)
}

pub(super) fn resume_workflow(rt: &Runtime, task: &Task) -> Result<Option<String>> {
    let target = super::context::recommended_target(task);
    let repo = rt.settings.github_editor.repository().unwrap_or_default();
    let Some(draft) = journal::pending(rt, task, target, repo)? else {
        return Ok(None);
    };
    let digest = rt
        .store
        .read(|db| Ok(super::context::source(db, task)?.digest))?;
    let version = super::context::current_source_version(task);
    if draft.source_digest != digest
        || draft.version != version
        || journal::needs_merge(rt, &draft)?
    {
        return Ok(None);
    }
    let receipt = publish_submission(
        rt,
        task,
        &draft,
        version,
        &digest,
        super::context::current_review_verdict(task).as_deref(),
    )?;
    Ok(Some(receipt.publication.remote_url))
}

fn verified_url(
    rt: &Runtime,
    task: &Task,
    target: &str,
    version: i64,
    digest: &str,
) -> Result<Option<String>> {
    Ok(rt
        .store
        .read(|db| db.verified_publication_exact(&task.id, target, version, digest))?
        .filter(|publication| {
            rt.settings
                .github_editor
                .repository()
                .is_some_and(|repo| repo.eq_ignore_ascii_case(&publication.repository))
        })
        .map(|publication| publication.remote_url))
}

fn adopt_matching_remote(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    target: PublicationTarget,
    version: i64,
    digest: &str,
    io: &mut impl GitHubIo,
) -> Result<Option<String>> {
    // Only a complete, previously issued journal entry can be reconciled
    // without the publisher. A body alone never proves a comment batch.
    let Some(mut draft) = journal::pending(rt, task, target, repo)? else {
        return Ok(None);
    };
    if draft.version != version
        || draft.source_digest != digest
        || !draft.comments.is_empty()
        || journal::needs_merge(rt, &draft)?
    {
        return Ok(None);
    }
    validate_submission(&draft, &task.id, version, Some(digest), repo)?;
    draft.body = remote::body_with_marker(
        &draft.body,
        &task.id,
        &super::context::current_source_digest(task),
    )?;
    if !journal::issued(rt, &draft)? {
        return Ok(None);
    }
    let identity = scan_identity(io, repo, &task.id, target).unwrap_or(Identity::Unknown);
    match identity {
        Identity::Unknown | Identity::Ambiguous => Err(uncertain(
            "remote lookup did not prove whether the current digest is published",
        )),
        Identity::None => Ok(None),
        Identity::Unique(remote) => {
            match target {
                PublicationTarget::Discussion => {
                    let node = read_discussion_io(
                        io,
                        &remote.id,
                        repo,
                        rt.settings
                            .github_editor
                            .ideas_category_id()
                            .context("Missing Ideas category.")?,
                    )?;
                    ensure!(
                        node["body"] == remote.body && node["title"] == remote.title,
                        "Remote discussion changed during reconciliation."
                    );
                }
                PublicationTarget::Issue => {
                    let issue = io.rest(
                        "GET",
                        &format!("/repos/{repo}/issues/{}", remote.number),
                        None,
                    )?;
                    let (id, number, _) =
                        verify_remote_issue(&issue, repo, &remote.title, &remote.body)?;
                    ensure!(
                        id == remote.id
                            && number == remote.number
                            && issue.get("pull_request").is_none(),
                        "Remote issue changed during reconciliation."
                    );
                }
            }
            if remote.title != draft.title || remote.body != draft.body {
                return Ok(None);
            }
            bind_remote(rt, task, repo, target, &remote)?;
            journal::main_receipt(rt, &draft, &remote.id, &remote.body)?;
            let receipt = record_publication(
                rt,
                task,
                repo,
                &draft,
                super::context::current_review_verdict(task).as_deref(),
                &remote,
                true,
            )?;
            Ok(Some(receipt.publication.remote_url))
        }
    }
}

/// Validate, publish, read back, verify, and durably record a publication.
pub(crate) fn publish_submission(
    rt: &Runtime,
    task: &Task,
    submission: &PublicationSubmission,
    expected_version: i64,
    expected_source_digest: &str,
    review_verdict: Option<&str>,
) -> Result<PublishedReceipt> {
    let cfg = &rt.settings.github_editor;
    ensure!(cfg.enabled, "GitHub Editor is disabled.");
    let repo = cfg.repository().context("Set github_editor.repository.")?;
    let mut live = LiveGitHub::new(rt, repo);
    publish_with(
        rt,
        task,
        submission,
        expected_version,
        expected_source_digest,
        review_verdict,
        &mut live,
    )
}

struct CheckedIo<'a, I> {
    rt: &'a Runtime,
    submission: &'a PublicationSubmission,
    inner: &'a mut I,
}

impl<I: GitHubIo> CheckedIo<'_, I> {
    fn guard(&self) -> Result<crate::store::TaskLock> {
        let s = self.submission;
        super::mutation_guard(self.rt, &s.task_id, s.version, &s.source_digest)
    }
}

impl<I: GitHubIo> GitHubIo for CheckedIo<'_, I> {
    fn bot_id(&self) -> Result<i64> {
        self.inner.bot_id()
    }

    fn graphql(&mut self, operation: &str, query: &str, variables: Value) -> Result<Value> {
        let _guard = (!query.trim_start().starts_with("query "))
            .then(|| self.guard())
            .transpose()?;
        self.inner.graphql(operation, query, variables)
    }

    fn rest(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let _guard = (method != "GET").then(|| self.guard()).transpose()?;
        self.inner.rest(method, path, body)
    }
}

fn publish_with(
    rt: &Runtime,
    task: &Task,
    submission: &PublicationSubmission,
    expected_version: i64,
    expected_source_digest: &str,
    review_verdict: Option<&str>,
    io: &mut impl GitHubIo,
) -> Result<PublishedReceipt> {
    let cfg = &rt.settings.github_editor;
    ensure!(
        submission.target == super::context::recommended_target(task),
        "Publication target does not match task mode."
    );
    let repo = cfg.repository().context("Set github_editor.repository.")?;
    let category_id = cfg
        .ideas_category_id()
        .context("Set github_editor.ideas_category_id.")?;
    verify_task_version_current(
        expected_version,
        expected_source_digest,
        submission.version,
        &submission.source_digest,
    )?;
    validate_submission(
        submission,
        &task.id,
        expected_version,
        Some(expected_source_digest),
        repo,
    )?;
    // Check the exact receipt under the publication lock so a concurrent writer
    // cannot publish between the check and the first remote request.
    let lock_key = crate::settings::digest(&json!(["github-editor", task.id]));
    let _lock = rt.store.lock(&lock_key[..32])?;
    verify_current(rt, submission)?;
    if let Some(publication) = rt.store.read(|db| {
        db.verified_publication_exact(
            &task.id,
            submission.target.as_str(),
            submission.version,
            &submission.source_digest,
        )
    })? {
        ensure!(
            publication.repository.eq_ignore_ascii_case(repo),
            "Publication repository changed."
        );
        return Ok(PublishedReceipt {
            publication,
            reused_remote: true,
        });
    }

    journal::begin(rt, task, repo, submission)?;
    let io = &mut CheckedIo {
        rt,
        submission,
        inner: io,
    };
    let mut final_submission = submission.clone();
    let (remote, reused_remote) = match submission.target {
        PublicationTarget::Discussion => {
            publish_discussion(rt, task, repo, category_id, &mut final_submission, io)?
        }
        PublicationTarget::Issue => {
            publish_issue(rt, task, repo, task.issue, &mut final_submission, io)?
        }
    };

    // Confirm the task was not superseded during remote publication.
    // Verification is the read-back receipt. It does not approve or merge.
    verify_current(rt, submission)?;
    record_publication(
        rt,
        task,
        repo,
        &final_submission,
        review_verdict,
        &remote,
        reused_remote,
    )
}

fn verify_current(rt: &Runtime, submission: &PublicationSubmission) -> Result<()> {
    super::require_source(
        rt,
        &submission.task_id,
        submission.version,
        &submission.source_digest,
    )
}

fn effect_key(task_id: &str, repo: &str, target: PublicationTarget) -> String {
    format!(
        "{task_id}:editor-{}:{repo}",
        match target {
            PublicationTarget::Discussion => "discussion",
            PublicationTarget::Issue => "issue",
        }
    )
}

fn binding(task: &Task, repo: &str) -> String {
    effect_key(&task.id, repo, PublicationTarget::Discussion)
}

fn uncertain(detail: &str) -> anyhow::Error {
    anyhow::anyhow!("{} {}", remote::UNCERTAIN_PREFIX, crate::redact(detail))
}

fn scan_identity(
    io: &mut impl GitHubIo,
    repo: &str,
    task_id: &str,
    target: PublicationTarget,
) -> Result<Identity> {
    match target {
        PublicationTarget::Discussion => remote::scan_discussions(io, repo, task_id),
        PublicationTarget::Issue => remote::scan_issues(io, repo, task_id),
    }
}

fn bind_remote(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    target: PublicationTarget,
    remote: &RemoteObject,
) -> Result<()> {
    rt.store.write(|db| {
        db.effect_confirmed(
            &effect_key(&task.id, repo, target),
            task,
            &json!({"id": remote.id, "number": remote.number, "url": remote.url}),
        )
    })
}

fn record_publication(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    submission: &PublicationSubmission,
    review_verdict: Option<&str>,
    remote: &RemoteObject,
    reused_remote: bool,
) -> Result<PublishedReceipt> {
    let pub_digest = publication_digest(submission);
    let assets_json = serde_json::to_string(&submission.assets)?;
    let verified_at = now();
    let publication = rt.store.write(|db| {
        let current = db.get(&task.id)?;
        super::require_evidence(db, &current)?;
        let source = super::context::source(db, &current)?;
        verify_task_version_current(
            super::context::current_source_version(&current),
            &source.digest,
            submission.version,
            &submission.source_digest,
        )?;
        let publication = db.upsert_publication(&NewPublication {
            task_id: task.id.clone(),
            repository: repo.to_owned(),
            target_type: submission.target.as_str().to_owned(),
            remote_id: Some(remote.id.clone()),
            remote_number: Some(remote.number),
            remote_url: remote.url.clone(),
            source_version: submission.version,
            source_digest: submission.source_digest.clone(),
            publication_digest: pub_digest,
            title: submission.title.clone(),
            telegram_summary: submission.telegram_summary.clone(),
            review_verdict: review_verdict.map(str::to_owned),
            assets_json,
            verified_at: Some(verified_at),
        })?;
        journal::complete(db, &current, submission, &publication, &source)?;
        Ok(publication)
    })?;
    Ok(PublishedReceipt {
        publication,
        reused_remote,
    })
}

fn guarded<T>(rt: &Runtime, task: &Task, key: &str, result: Result<T>) -> Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            if error.downcast_ref::<gh_app::RequestRejected>().is_some() {
                rt.store.write(|db| db.clear_effect(key, task))?;
                return Err(error);
            }
            Err(uncertain(&format!("{error:#}")))
        }
    }
}

fn discussion_id(rt: &Runtime, task: &Task, repo: &str) -> Result<Option<String>> {
    if let Some(p) = rt
        .store
        .read(|db| db.publication_by_remote(&task.id, "discussion"))?
    {
        ensure!(
            p.repository.eq_ignore_ascii_case(repo),
            "Discussion repository changed."
        );
        return Ok(p.remote_id);
    }
    if task.source == "github" {
        let admitted = rt
            .store
            .read(|db| db.events(Some(&task.id), 1, None, Some("github_dispatch_admitted")))?;
        if let Some(origin) = admitted
            .first()
            .map(|event| &event["data"])
            .filter(|data| data["kind"] == "discussion")
        {
            ensure!(
                origin["category_id"].as_str() == rt.settings.github_editor.ideas_category_id(),
                "Dispatch category changed."
            );
            return Ok(Some(string(origin, "node_id")?.to_owned()));
        }
    }
    let (_, receipt) = rt.store.effect(&binding(task, repo))?;
    Ok(receipt["id"].as_str().map(str::to_owned))
}

pub(super) fn issue_context(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    source: &str,
    number: i64,
) -> Result<Value> {
    let token = gh_app::installation_token(rt, repo, "issues")?;
    let issue = gh_app::request(
        rt,
        "GET",
        &format!("/repos/{repo}/issues/{number}"),
        &token,
        None,
    )?;
    ensure!(
        issue["number"] == number && issue.get("pull_request").is_none(),
        "Issue identity changed."
    );
    journal::observed(rt, task, source, &issue)?;
    Ok(super::context::redact_value(
        &json!({"title":issue["title"],"body":issue["body"]}),
    ))
}

pub(super) fn discussion_context(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    source: &str,
) -> Result<String> {
    let Some(id) = discussion_id(rt, task, repo)? else {
        return Ok("No Discussion published yet.".into());
    };
    let mut io = LiveGitHub::new(rt, repo);
    let category = rt
        .settings
        .github_editor
        .ideas_category_id()
        .context("Missing Ideas category.")?;
    let node = read_discussion_io(&mut io, &id, repo, category)?;
    journal::observed(rt, task, source, &node)?;
    let bot = io.bot_id()?;
    let history = Threads::load_with(&mut |op, q, v| io.graphql(op, q, v), &id, bot)?;
    Ok(crate::redact(&format!(
        "Discussion {}\nManaged comments by key: {}\n\n{}\n{}",
        string(&node, "url")?,
        serde_json::to_string(&history)?,
        string(&node, "title")?,
        string(&node, "body")?
    )))
}

fn read_discussion_io(
    io: &mut impl GitHubIo,
    id: &str,
    repo: &str,
    category: &str,
) -> Result<Value> {
    let query = format!(
        "query VerifyDiscussion($id:ID!) {{ node(id:$id) {{ ... on Discussion {{ {DISCUSSION_FIELDS} }} }} }}"
    );
    let data = io.graphql("VerifyDiscussion", &query, json!({"id": id}))?;
    let node = &data["node"];
    ensure!(node["id"] == id, "Discussion ID changed.");
    verify_remote_discussion(
        node,
        repo,
        category,
        string(node, "title")?,
        string(node, "body")?,
    )?;
    Ok(node.clone())
}

fn publish_discussion(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    category_id: &str,
    submission: &mut PublicationSubmission,
    io: &mut impl GitHubIo,
) -> Result<(RemoteObject, bool)> {
    let needs_history = !submission.comments.is_empty() || submission.body.contains("{{comment:");
    let mut history = if needs_history {
        let mut prior = discussion_id(rt, task, repo)?;
        if prior.is_none() {
            match scan_identity(io, repo, &task.id, PublicationTarget::Discussion) {
                Ok(Identity::Unique(remote)) => {
                    read_discussion_io(io, &remote.id, repo, category_id)?;
                    bind_remote(rt, task, repo, PublicationTarget::Discussion, &remote)?;
                    prior = Some(remote.id);
                }
                Ok(Identity::None) => {}
                _ => {
                    return Err(uncertain(
                        "Discussion history lookup could not confirm identity",
                    ));
                }
            }
        }
        if let Some(id) = prior.as_deref() {
            let bot = io.bot_id()?;
            Threads::load_with(&mut |op, q, v| io.graphql(op, q, v), id, bot)?
        } else {
            Threads::default()
        }
    } else {
        Threads::default()
    };
    let marker_digest = super::context::current_source_digest(task);
    let initial = remote::body_with_marker(
        &history.plan(&submission.comments, &submission.body)?,
        &task.id,
        &marker_digest,
    )?;
    let (id, created) = ensure_discussion(rt, task, repo, category_id, submission, &initial, io)?;
    let existing = read_discussion_io(io, &id, repo, category_id)?;
    journal::check_main(rt, submission, &existing)?;
    if existing["title"] == submission.title && existing["body"] == initial {
        journal::main_receipt(rt, submission, &id, &initial)?;
    }
    let bot = if needs_history { io.bot_id()? } else { 0 };
    let mut query = |op: &str, q: &str, v| io.graphql(op, q, v);
    for comment in &submission.comments {
        if history.comment_id(&comment.key()).is_none() {
            journal::require_unconfirmed(rt, submission, comment)?;
        }
        history
            .publish(&mut query, &id, bot, std::slice::from_ref(comment), "")
            .map_err(|error| uncertain(&format!("Discussion comment: {error:#}")))?;
        let remote_id = history
            .comment_id(&comment.key())
            .context("Missing comment read-back.")?;
        journal::comment_receipt(rt, submission, comment, remote_id)?;
    }
    submission.body = remote::body_with_marker(
        &history.publish(&mut query, &id, bot, &[], &submission.body)?,
        &task.id,
        &marker_digest,
    )?;

    let mut node = read_discussion_io(io, &id, repo, category_id)?;
    if node["title"] != submission.title || node["body"] != submission.body {
        verify_current(rt, submission)?;
        journal::check_main(rt, submission, &node)?;
        journal::intent(rt, submission, &submission.body)?;
        let key = binding(task, repo);
        guarded(
            rt,
            task,
            &key,
            io.graphql(
                "UpdateEditorDiscussion",
                "mutation UpdateEditorDiscussion($input:UpdateDiscussionInput!) { updateDiscussion(input:$input) { discussion { id } } }",
                json!({"input":{"discussionId":id,"title":submission.title,"body":submission.body}}),
            ),
        )?;
        node = read_discussion_io(io, &id, repo, category_id)?;
    }
    let (remote_id, number, url) = verify_remote_discussion(
        &node,
        repo,
        category_id,
        &submission.title,
        &submission.body,
    )?;
    journal::main_receipt(rt, submission, &remote_id, &submission.body)?;
    Ok((
        RemoteObject {
            id: remote_id,
            number,
            url,
            title: submission.title.clone(),
            body: submission.body.clone(),
        },
        !created,
    ))
}

fn ensure_discussion(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    category_id: &str,
    submission: &PublicationSubmission,
    initial_body: &str,
    io: &mut impl GitHubIo,
) -> Result<(String, bool)> {
    if let Some(id) = discussion_id(rt, task, repo)? {
        return Ok((id, false));
    }
    let key = binding(task, repo);
    let mut recover = || -> Result<Option<String>> {
        match scan_identity(io, repo, &task.id, PublicationTarget::Discussion) {
            Ok(Identity::Unique(remote)) => {
                bind_remote(rt, task, repo, PublicationTarget::Discussion, &remote)?;
                Ok(Some(remote.id))
            }
            Ok(Identity::None) => Ok(None),
            Ok(Identity::Unknown | Identity::Ambiguous) | Err(_) => Err(uncertain(
                "remote lookup did not prove whether the current digest is published",
            )),
        }
    };
    if let Some(id) = recover()? {
        return Ok((id, false));
    }
    let (state, _) = rt.store.effect(&key)?;
    if state.as_deref() == Some("sent") {
        return Err(uncertain("Discussion creation has not been confirmed"));
    }
    let inserted = rt.store.write(|db| {
        super::require_editor(rt, &db.get(&task.id)?)?;
        db.effect_started(&key, task)
    })?;
    if !inserted {
        return Err(uncertain(
            "another publication attempt is still unconfirmed",
        ));
    }
    if let Some(id) = recover()? {
        return Ok((id, false));
    }
    let (owner, name) = repo
        .split_once('/')
        .context("Invalid github_editor.repository format.")?;
    let repo_data = guarded(
        rt,
        task,
        &key,
        io.graphql(
            "EditorDiscussionRepo",
            "query EditorDiscussionRepo($owner:String!,$name:String!,$category:ID!) {
                repository(owner:$owner,name:$name) { id isArchived hasDiscussionsEnabled }
                category:node(id:$category) { ... on DiscussionCategory { id repository { id } } }
            }",
            json!({"owner": owner, "name": name, "category": category_id}),
        ),
    )?;
    let repo_id = string(&repo_data["repository"], "id")?;
    ensure!(
        repo_data["repository"]["hasDiscussionsEnabled"] == true
            && repo_data["category"]["repository"]["id"] == repo_id,
        "Target repository Discussions or Ideas category is invalid."
    );
    let query = format!(
        "mutation CreateEditorDiscussion($input:CreateDiscussionInput!) {{
            createDiscussion(input:$input) {{ discussion {{ {DISCUSSION_FIELDS} }} }}
        }}"
    );
    verify_current(rt, submission)?;
    journal::intent(rt, submission, initial_body)?;
    let data = guarded(
        rt,
        task,
        &key,
        io.graphql(
            "CreateEditorDiscussion",
            &query,
            json!({
                "input": {
                    "repositoryId": repo_id,
                    "categoryId": category_id,
                    "title": submission.title,
                    "body": initial_body,
                }
            }),
        ),
    )?;
    let node = &data["createDiscussion"]["discussion"];
    let (id, number, url) =
        verify_remote_discussion(node, repo, category_id, &submission.title, initial_body)?;
    // Bind before comments so a lost receipt reuses this topic. This is not approval.
    rt.store.write(|db| {
        db.effect_confirmed(&key, task, &json!({"id": id, "number": number, "url": url}))
    })?;
    Ok((id, true))
}

fn publish_issue(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    linked_issue: Option<i64>,
    submission: &mut PublicationSubmission,
    io: &mut impl GitHubIo,
) -> Result<(RemoteObject, bool)> {
    let marker_digest = super::context::current_source_digest(task);
    submission.body = remote::body_with_marker(&submission.body, &task.id, &marker_digest)?;
    let existing = rt
        .store
        .read(|db| db.publication_by_remote(&task.id, "issue"))?;
    ensure!(
        existing
            .as_ref()
            .is_none_or(|p| p.repository.eq_ignore_ascii_case(repo)),
        "Issue repository changed."
    );

    let known_number = existing
        .as_ref()
        .and_then(|prev| prev.remote_number)
        .or(linked_issue);
    let key = effect_key(&task.id, repo, PublicationTarget::Issue);
    let (number, created) = if let Some(number) = known_number {
        (number, false)
    } else {
        match scan_identity(io, repo, &task.id, PublicationTarget::Issue) {
            Ok(Identity::Unique(remote)) => {
                bind_remote(rt, task, repo, PublicationTarget::Issue, &remote)?;
                (remote.number, false)
            }
            Ok(Identity::None) => create_issue(rt, task, repo, submission, io, &key)?,
            Ok(Identity::Unknown | Identity::Ambiguous) | Err(_) => {
                return Err(uncertain(
                    "remote lookup did not prove whether the current digest is published",
                ));
            }
        }
    };
    let payload = json!({"title": submission.title, "body": submission.body});
    let current = guarded(
        rt,
        task,
        &key,
        io.rest("GET", &format!("/repos/{repo}/issues/{number}"), None),
    )?;
    ensure!(
        current["number"] == number && current.get("pull_request").is_none(),
        "Issue identity changed before publication."
    );
    let issue = if current["title"] == submission.title && current["body"] == submission.body {
        current
    } else {
        verify_current(rt, submission)?;
        journal::check_main(rt, submission, &current)?;
        journal::intent(rt, submission, &submission.body)?;
        guarded(
            rt,
            task,
            &key,
            io.rest(
                "PATCH",
                &format!("/repos/{repo}/issues/{number}"),
                Some(&payload),
            ),
        )?
    };
    let (node_id, number, url) =
        verify_remote_issue(&issue, repo, &submission.title, &submission.body)?;
    let readback = guarded(
        rt,
        task,
        &key,
        io.rest("GET", &format!("/repos/{repo}/issues/{number}"), None),
    )?;
    let (read_id, read_number, _) =
        verify_remote_issue(&readback, repo, &submission.title, &submission.body)?;
    ensure!(
        read_id == node_id && read_number == number && readback.get("pull_request").is_none(),
        "Issue identity changed during read-back."
    );
    journal::main_receipt(rt, submission, &node_id, &submission.body)?;
    if !submission.comments.is_empty() {
        let bot = io.bot_id()?;
        let mut seen = issue_comments(io, repo, number, bot)?;
        for comment in &submission.comments {
            if !seen.contains_key(&comment.body) {
                journal::require_unconfirmed(rt, submission, comment)?;
                verify_current(rt, submission)?;
                guarded(
                    rt,
                    task,
                    &key,
                    io.rest(
                        "POST",
                        &format!("/repos/{repo}/issues/{number}/comments"),
                        Some(&json!({"body":comment.body})),
                    ),
                )?;
                seen = issue_comments(io, repo, number, bot)?;
            }
            let id = seen
                .get(&comment.body)
                .ok_or_else(|| uncertain("missing Issue comment read-back"))?;
            journal::comment_receipt(rt, submission, comment, id)?;
        }
    }
    let remote = RemoteObject {
        id: node_id,
        number,
        url,
        title: submission.title.clone(),
        body: submission.body.clone(),
    };
    bind_remote(rt, task, repo, PublicationTarget::Issue, &remote)?;
    Ok((remote, !created))
}

fn issue_comments(
    io: &mut impl GitHubIo,
    repo: &str,
    number: i64,
    bot: i64,
) -> Result<std::collections::HashMap<String, String>> {
    let mut seen = std::collections::HashMap::new();
    for page in 1..=100 {
        let listing = io
            .rest(
                "GET",
                &format!("/repos/{repo}/issues/{number}/comments?per_page=100&page={page}"),
                None,
            )
            .map_err(|err| uncertain(&format!("comment lookup failed: {err:#}")))?;
        let items = listing
            .as_array()
            .ok_or_else(|| uncertain("malformed comment lookup"))?;
        for item in items {
            let body = item["body"]
                .as_str()
                .ok_or_else(|| uncertain("missing comment body"))?;
            let author = item["user"]["id"]
                .as_i64()
                .ok_or_else(|| uncertain("missing comment author"))?;
            if author != bot {
                continue;
            }
            let id = item["id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| uncertain("missing comment id"))?;
            seen.entry(body.to_owned())
                .or_insert_with(|| id.to_string());
        }
        if items.len() < 100 {
            return Ok(seen);
        }
    }
    Err(uncertain("comment lookup truncated"))
}

fn create_issue(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    submission: &PublicationSubmission,
    io: &mut impl GitHubIo,
    key: &str,
) -> Result<(i64, bool)> {
    let (state, _) = rt.store.effect(key)?;
    if state.as_deref() == Some("sent") {
        return Err(uncertain("Issue creation has not been confirmed"));
    }
    let inserted = rt.store.write(|db| {
        super::require_editor(rt, &db.get(&task.id)?)?;
        db.effect_started(key, task)
    })?;
    if !inserted {
        return Err(uncertain(
            "another publication attempt is still unconfirmed",
        ));
    }
    match scan_identity(io, repo, &task.id, PublicationTarget::Issue) {
        Ok(Identity::Unique(remote)) => {
            bind_remote(rt, task, repo, PublicationTarget::Issue, &remote)?;
            return Ok((remote.number, false));
        }
        Ok(Identity::None) => {}
        _ => return Err(uncertain("issue lookup did not establish absence")),
    }
    verify_current(rt, submission)?;
    journal::intent(rt, submission, &submission.body)?;
    let created = guarded(
        rt,
        task,
        key,
        io.rest(
            "POST",
            &format!("/repos/{repo}/issues"),
            Some(&json!({"title": submission.title, "body": submission.body})),
        ),
    )?;
    let (id, number, url) =
        verify_remote_issue(&created, repo, &submission.title, &submission.body)?;
    bind_remote(
        rt,
        task,
        repo,
        PublicationTarget::Issue,
        &RemoteObject {
            id,
            number,
            url,
            title: submission.title.clone(),
            body: submission.body.clone(),
        },
    )?;
    Ok((number, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github_editor::diagnostics;
    use crate::store::TaskMode;
    use anyhow::bail;

    mod required;
    mod workflow;

    struct Fake {
        comments: Vec<Value>,
        drop_comment: Option<usize>,
        discussions: Vec<Value>,
        issues: Vec<Value>,
        creates: usize,
        updates: usize,
        fail_scan: bool,
        lose_create_response: bool,
        on_lookup: Option<Box<dyn FnOnce() -> Result<()>>>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                comments: Vec::new(),
                drop_comment: None,
                discussions: Vec::new(),
                issues: Vec::new(),
                creates: 0,
                updates: 0,
                fail_scan: false,
                lose_create_response: false,
                on_lookup: None,
            }
        }
    }

    impl GitHubIo for Fake {
        fn bot_id(&self) -> Result<i64> {
            Ok(99)
        }
        fn graphql(&mut self, operation: &str, _query: &str, variables: Value) -> Result<Value> {
            if self.fail_scan && operation == "EditorDiscussionScan" {
                bail!("lookup transport failed");
            }
            match operation {
                "EditorDiscussionScan" => Ok(json!({
                    "repository": {
                        "discussions": {
                            "nodes": self.discussions.clone(),
                            "pageInfo": {"hasNextPage": false, "endCursor": null}
                        }
                    }
                })),
                "EditorDiscussionRepo" => Ok(json!({
                    "repository": {"id": "R1", "isArchived": false, "hasDiscussionsEnabled": true},
                    "category": {"id": "DIC_category", "repository": {"id": "R1"}}
                })),
                "CreateEditorDiscussion" => {
                    self.creates += 1;
                    let input = &variables["input"];
                    let node = json!({
                        "id": format!("D{}", self.creates),
                        "author":{"databaseId":99},
                        "number": 10 + self.creates,
                        "title": input["title"],
                        "body": input["body"],
                        "url": format!("https://github.com/acme/repo/discussions/{}", 10 + self.creates),
                        "repository": {"nameWithOwner": "acme/repo"},
                        "category": {"id": "DIC_category"}
                    });
                    self.discussions.push(node.clone());
                    if self.lose_create_response {
                        bail!("connection lost after create");
                    }
                    Ok(json!({"createDiscussion": {"discussion": node}}))
                }
                "VerifyDiscussion" => {
                    let id = variables["id"].as_str().unwrap_or_default();
                    let node = self
                        .discussions
                        .iter()
                        .find(|node| node["id"] == id)
                        .cloned()
                        .context("missing discussion")?;
                    Ok(json!({"node": node}))
                }
                "UpdateEditorDiscussion" => {
                    self.updates += 1;
                    let input = &variables["input"];
                    let id = input["discussionId"].as_str().unwrap_or_default();
                    let node = self
                        .discussions
                        .iter_mut()
                        .find(|node| node["id"] == id)
                        .context("missing discussion")?;
                    node["title"] = input["title"].clone();
                    node["body"] = input["body"].clone();
                    Ok(json!({"updateDiscussion": {"discussion": {"id": id}}}))
                }
                "EditorThreads" => {
                    let mut nodes = Vec::new();
                    for item in &self.comments {
                        if item["replyTo"]["id"] == variables["id"]
                            || (item["replyTo"].is_null()
                                && item["discussion"]["id"] == variables["id"])
                        {
                            let mut node = item.clone();
                            node["replies"] = json!({"totalCount":self.comments.iter().filter(|c| c["replyTo"]["id"] == item["id"]).count()});
                            nodes.push(node);
                        }
                    }
                    Ok(json!({"node":{"page":{"nodes":nodes,"pageInfo":{"hasNextPage":false}}}}))
                }
                "AddEditorDiscussionComment" => {
                    let input = &variables["input"];
                    let id = format!("C{}", self.comments.len() + 1);
                    self.comments.push(json!({"id":id,"url":format!("https://github.com/acme/repo/discussions/11#{id}"),
                        "body":input["body"],"discussion":{"id":input["discussionId"]},"author":{"databaseId":99},
                        "replyTo":input.get("replyToId").map(|id|json!({"id":id}))}));
                    if self.drop_comment == Some(self.comments.len()) {
                        bail!("connection lost after comment")
                    }
                    Ok(json!({"addDiscussionComment":{"comment":{"id":id}}}))
                }
                "VerifyEditorComment" => {
                    Ok(json!({"node":self.comments.iter().find(|c| c["id"] == variables["id"])}))
                }
                other => bail!("unexpected graphql {other}"),
            }
        }

        fn rest(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
            if self.fail_scan && path.contains("?state=all") {
                bail!("lookup transport failed");
            }
            if path.contains("?state=all") {
                if let Some(hook) = self.on_lookup.take() {
                    hook()?;
                }
                return Ok(Value::Array(self.issues.clone()));
            }
            if path.ends_with("/comments") || path.contains("/comments?") {
                if method == "GET" {
                    return Ok(json!(self.comments));
                }
                let comment = json!({"id":self.comments.len()+1, "user":{"id":99}, "body":body.context("missing comment")?["body"]});
                self.comments.push(comment.clone());
                if self.drop_comment == Some(self.comments.len()) {
                    bail!("connection lost after comment")
                }
                return Ok(comment);
            }
            if method == "POST" && path.ends_with("/issues") {
                self.creates += 1;
                let body = body.context("missing issue body")?;
                let number = 40 + self.creates as i64;
                let issue = json!({
                    "node_id": format!("I{}", self.creates),
                    "user":{"id":99},
                    "number": number,
                    "title": body["title"],
                    "body": body["body"],
                    "html_url": format!("https://github.com/acme/repo/issues/{number}")
                });
                self.issues.push(issue.clone());
                if self.lose_create_response {
                    bail!("connection lost after create");
                }
                return Ok(issue);
            }
            if let Some(number) = path
                .rsplit('/')
                .next()
                .and_then(|raw| raw.parse::<i64>().ok())
            {
                let issue = self
                    .issues
                    .iter_mut()
                    .find(|issue| issue["number"] == number)
                    .context("missing issue")?;
                if method == "PATCH" {
                    self.updates += 1;
                    let body = body.context("missing patch")?;
                    issue["title"] = body["title"].clone();
                    issue["body"] = body["body"].clone();
                }
                return Ok(issue.clone());
            }
            bail!("unexpected rest {method} {path}")
        }
    }

    fn runtime() -> Result<(tempfile::TempDir, Runtime)> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n",
        )?;
        Ok((dir, rt))
    }

    fn task_and_submission(
        rt: &Runtime,
        target: PublicationTarget,
    ) -> Result<(Task, PublicationSubmission)> {
        let mode = match target {
            PublicationTarget::Issue => TaskMode::Development,
            PublicationTarget::Discussion => TaskMode::Brainstorming,
        };
        let task = rt.store.write(|db| {
            db.add_fixture(
                &mode.spec_from_text("Publish the current digest only.")?,
                json!({}),
                mode,
            )
        })?;
        let submission = PublicationSubmission {
            task_id: task.id.clone(),
            target,
            version: crate::github_editor::context::current_source_version(&task),
            title: "Current status".into(),
            body: "The latest digest is ready.".into(),
            assets: Vec::new(),
            telegram_summary: "Latest digest ready.".into(),
            source_digest: rt
                .store
                .read(|db| Ok(super::super::context::source(db, &task)?.digest))?,
            comments: Vec::new(),
        };
        Ok((task, submission))
    }

    fn reject(store: &crate::store::Store, task: &Task) -> Result<()> {
        let rejected = store.write(|db| {
            crate::brainstorming::reject_root(
                db,
                task,
                "Stop publishing.",
                crate::brainstorming::local_actor()?,
            )
        })?;
        assert!(crate::workspace::current_root_rejection(&rejected));
        assert_eq!(
            super::super::context::current_source_digest(task),
            super::super::context::current_source_digest(&rejected)
        );
        Ok(())
    }

    #[test]
    fn editor_lifecycle_scheduling_and_queued_claims() -> Result<()> {
        use super::super::scheduler::enqueue_missing_jobs;
        let (_dir, rt) = runtime()?;
        let make = || task_and_submission(&rt, PublicationTarget::Issue).map(|(t, _)| t);
        let legacy = make()?;
        let child = make()?;
        let linked = make()?;
        let rejected = make()?;
        let queued = make()?;
        let eligible = make()?;
        rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_remove(data,'$.workspace_lifecycle') WHERE id=?",
                [&legacy.id],
            )?;
            db.execute(
                "UPDATE tasks SET parent_id=? WHERE id=?",
                [&eligible.id, &child.id],
            )?;
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.workspace_root_id',?) WHERE id=?",
                [&eligible.id, &linked.id],
            )?;
            Ok(())
        })?;
        reject(&rt.store, &rejected)?;
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        for task in [&queued, &eligible] {
            super::super::workflow_sync(&rt, task)?;
            rt.store
                .event("review", json!({"summary":"New finding"}), Some(task), None)?;
        }
        let count = enqueue_missing_jobs(&rt)?;
        assert_eq!(count, 2, "only eligible and queued should be scheduled");
        for t in [&legacy, &child, &linked, &rejected] {
            assert!(
                rt.store
                    .read(|db| db.list_editor_jobs(Some(&t.id), 10))?
                    .is_empty()
            );
        }
        let job = rt
            .store
            .read(|db| db.list_editor_jobs(Some(&queued.id), 1))?
            .remove(0);
        reject(&rt.store, &queued)?;
        assert!(rt.store.write(|db| db.claim_editor_job(&job.id)).is_err());
        let claimed = rt
            .store
            .write(|db| db.claim_next_editor_job(crate::now()))?
            .unwrap();
        assert_eq!(claimed.task_id, eligible.id);
        assert!(
            rt.store
                .write(|db| db.claim_next_editor_job(crate::now()))?
                .is_none()
        );
        assert_eq!(rt.store.read(|db| db.get_editor_job(&job.id))?.attempts, 0);
        Ok(())
    }

    #[test]
    fn editor_lifecycle_rejection_during_remote_lookup_stops_writes() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, sub) = task_and_submission(&rt, PublicationTarget::Issue)?;
        let mut io = Fake::new();
        let owner = task.clone();
        let store = rt.store.clone();
        io.on_lookup = Some(Box::new(move || reject(&store, &owner)));
        let result = publish_with(
            &rt,
            &task,
            &sub,
            sub.version,
            &sub.source_digest,
            None,
            &mut io,
        );
        assert!(io.on_lookup.is_none());
        assert!(rt.store.read(|db| db.pending_effects())?.is_empty());
        assert_eq!(
            (io.creates, io.updates),
            (0, 0),
            "rejection during lookup must cancel the write"
        );
        assert!(result.is_err());
        assert!(
            rt.store
                .read(|db| db.list_publications(&task.id))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn editor_lifecycle_legacy_and_child_cannot_publish_from_old_snapshot() -> Result<()> {
        for legacy in [true, false] {
            let (_dir, rt) = runtime()?;
            let (task, sub) = task_and_submission(&rt, PublicationTarget::Issue)?;
            let (owner, _) = task_and_submission(&rt, PublicationTarget::Issue)?;
            rt.store.write(|db| {
                if legacy { db.execute("UPDATE tasks SET data=json_remove(data,'$.workspace_lifecycle') WHERE id=?", [&task.id])?; }
                else { db.execute("UPDATE tasks SET parent_id=? WHERE id=?", [&owner.id,&task.id])?; }
                Ok(())
            })?;
            let mut io = Fake::new();
            let result = publish_with(
                &rt,
                &task,
                &sub,
                sub.version,
                &sub.source_digest,
                None,
                &mut io,
            );
            assert_eq!((io.creates, io.updates), (0, 0), "legacy={legacy}");
            assert!(result.is_err());
        }
        Ok(())
    }

    #[test]
    fn editor_lifecycle_readback_after_rejection_never_replays_a_write() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, sub) = task_and_submission(&rt, PublicationTarget::Issue)?;
        let mut io = Fake::new();
        io.lose_create_response = true;
        let publish = |io: &mut Fake| {
            publish_with(&rt, &task, &sub, sub.version, &sub.source_digest, None, io)
        };
        assert!(publish(&mut io).is_err());
        assert_eq!((io.creates, io.updates), (1, 0));
        reject(&rt.store, &task)?;
        let current = rt.store.get(&task.id)?;
        let url = adopt_matching_remote(
            &rt,
            &current,
            "acme/repo",
            sub.target,
            sub.version,
            &sub.source_digest,
            &mut io,
        )?;
        assert!(url.is_some());
        assert!(publish(&mut io).is_err());
        assert_eq!((io.creates, io.updates), (1, 0));
        assert!(crate::workspace::current_root_rejection(
            &rt.store.get(&task.id)?
        ));
        Ok(())
    }

    #[test]
    fn issue_publish_does_not_duplicate_a_remote_write() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, submission) = task_and_submission(&rt, PublicationTarget::Issue)?;
        let phase = task.phase.clone();
        let data = task.data.clone();
        let mut fake = Fake::new();
        let first = publish_with(
            &rt,
            &task,
            &submission,
            submission.version,
            &submission.source_digest,
            Some("pass"),
            &mut fake,
        )?;
        assert_eq!(fake.creates, 1);
        assert!(first.publication.verified_at.is_some());
        let second = publish_with(
            &rt,
            &task,
            &submission,
            submission.version,
            &submission.source_digest,
            Some("pass"),
            &mut fake,
        )?;
        assert_eq!(fake.creates, 1);
        assert_eq!(fake.updates, 0);
        assert_eq!(second.publication.id, first.publication.id);
        assert!(second.reused_remote);
        let stored = rt.store.get(&task.id)?;
        assert_eq!(stored.phase, phase);
        assert_eq!(stored.data, data);
        let facts = rt
            .store
            .read(|db| diagnostics::delivery_facts(db, &stored))?;
        assert_eq!(
            facts["current_verified"]["publication_digest"],
            first.publication.publication_digest
        );
        assert_eq!(
            facts["does_not_imply"],
            json!(["approval", "merge", "project_file_write"])
        );
        assert!(facts.get("approved").is_none());
        Ok(())
    }

    #[test]
    fn disconnected_after_create_reconciles_readback_before_any_repeat() -> Result<()> {
        for target in [PublicationTarget::Issue, PublicationTarget::Discussion] {
            let (_dir, rt) = runtime()?;
            let (task, submission) = task_and_submission(&rt, target)?;
            let mut fake = Fake::new();
            fake.lose_create_response = true;
            let publish = |io: &mut Fake| {
                publish_with(
                    &rt,
                    &task,
                    &submission,
                    submission.version,
                    &submission.source_digest,
                    None,
                    io,
                )
            };
            let error = publish(&mut fake).unwrap_err();
            assert!(
                diagnostics::is_uncertain_message(&format!("{error:#}")),
                "{error:#}"
            );
            assert_eq!(fake.creates, 1);
            assert!(
                verified_url(
                    &rt,
                    &task,
                    target.as_str(),
                    submission.version,
                    &submission.source_digest
                )?
                .is_none()
            );
            let reconcile = |io: &mut Fake| {
                adopt_matching_remote(
                    &rt,
                    &task,
                    "acme/repo",
                    target,
                    submission.version,
                    &submission.source_digest,
                    io,
                )
            };
            fake.fail_scan = true;
            assert!(reconcile(&mut fake).is_err());
            fake.fail_scan = false;
            let url = reconcile(&mut fake)?.context("Missing recovered remote receipt")?;
            let receipt = publish(&mut fake)?;
            assert!(receipt.reused_remote);
            assert_eq!(receipt.publication.remote_url, url);
            assert_eq!((fake.creates, fake.updates), (1, 0));
            assert_eq!(rt.store.get(&task.id)?.data, task.data);
        }
        Ok(())
    }

    #[test]
    fn uncertain_discussion_is_adopted_without_a_second_create() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, submission) = task_and_submission(&rt, PublicationTarget::Discussion)?;
        let marked = remote::body_with_marker(
            &submission.body,
            &task.id,
            &super::super::context::current_source_digest(&task),
        )?;
        let mut fake = Fake::new();
        fake.discussions.push(json!({
            "id": "D9",
            "author":{"databaseId":99},
            "number": 9,
            "title": submission.title,
            "body": marked,
            "url": "https://github.com/acme/repo/discussions/9",
            "repository": {"nameWithOwner": "acme/repo"},
            "category": {"id": "DIC_category"}
        }));
        journal::begin(&rt, &task, "acme/repo", &submission)?;
        journal::intent(&rt, &submission, &marked)?;
        rt.store.write(|db| {
            db.effect_started(
                &effect_key(&task.id, "acme/repo", PublicationTarget::Discussion),
                &task,
            )
        })?;
        let receipt = publish_with(
            &rt,
            &task,
            &submission,
            submission.version,
            &submission.source_digest,
            None,
            &mut fake,
        )?;
        assert_eq!(fake.creates, 0);
        assert_eq!(
            receipt.publication.remote_url,
            "https://github.com/acme/repo/discussions/9"
        );
        assert!(receipt.publication.verified_at.is_some());
        let (state, _) = rt.store.effect(&effect_key(
            &task.id,
            "acme/repo",
            PublicationTarget::Discussion,
        ))?;
        assert_eq!(state.as_deref(), Some("confirmed"));
        Ok(())
    }

    #[test]
    fn late_report_blocks_an_otherwise_current_editor_submission() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let task = rt.store.write(|db| {
            let task = db.add_fixture(&crate::brainstorming::spec_from_text("Review a draft")?,json!({}),TaskMode::Brainstorming)?;
            let manifest = json!({"format":1,"artifact":"topic","base":"a".repeat(40),
                "summary":"Draft", "paths":["guide.md"],"citations":[],
                "implementation_acceptance":["Verify the current evidence."]});
            let docs = json!({"guide.md":"Read receipts before retrying.","loop-manifest.json":manifest.to_string()});
            let prompt = json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
                "digest":crate::brainstorming::document_digest(&docs)?,"documents":docs,"optional":true});
            crate::brainstorming::test_delivery(db,&task,&prompt)
        })?;
        let submission = PublicationSubmission {
            task_id: task.id.clone(),
            target: PublicationTarget::Discussion,
            version: crate::github_editor::context::current_source_version(&task),
            source_digest: rt
                .store
                .read(|db| Ok(super::super::context::source(db, &task)?.digest))?,
            title: "Review".into(),
            body: "Record the delivery.".into(),
            telegram_summary: "Draft".into(),
            comments: Vec::new(),
            assets: Vec::new(),
        };
        verify_current(&rt, &submission)?;
        rt.store.write(|db| {
            db.event(
                "research_report_amendment",
                json!({"message":"Withdraw the old rule"}),
                Some(&task),
                None,
            )
        })?;
        let mut io = Fake::new();
        let err = publish_with(
            &rt,
            &task,
            &submission,
            submission.version,
            &submission.source_digest,
            None,
            &mut io,
        )
        .unwrap_err();
        assert!(err.to_string().contains("evidence"), "{err:#}");
        assert_eq!((io.creates, io.updates), (0, 0));
        assert!(
            rt.store
                .read(|db| db.list_publications(&task.id))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn forged_or_ambiguous_marker_cannot_authorize_a_write() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, submission) = task_and_submission(&rt, PublicationTarget::Issue)?;
        let mut io = Fake::new();
        let marker = remote::publication_marker(&task.id, &submission.source_digest);
        io.issues
            .push(json!({"node_id":"I1","number":1,"user":{"id":100},
            "title":"Unrelated","body":marker,"html_url":"https://github.com/acme/repo/issues/1"}));
        let publish = |io: &mut Fake| {
            publish_with(
                &rt,
                &task,
                &submission,
                submission.version,
                &submission.source_digest,
                None,
                io,
            )
        };
        assert!(publish(&mut io).is_err());
        io.issues[0]["user"]["id"] = json!(99);
        io.issues.push(io.issues[0].clone());
        assert!(publish(&mut io).is_err());
        assert_eq!((io.creates, io.updates), (0, 0));
        Ok(())
    }

    #[test]
    fn failed_lookup_does_not_write_and_older_digest_is_not_current() -> Result<()> {
        let (_dir, rt) = runtime()?;
        let (task, submission) = task_and_submission(&rt, PublicationTarget::Issue)?;
        rt.store.write(|db| {
            db.upsert_publication(&NewPublication {
                task_id: task.id.clone(),
                repository: "acme/repo".into(),
                target_type: "issue".into(),
                remote_id: Some("I-old".into()),
                remote_number: Some(2),
                remote_url: "https://github.com/acme/repo/issues/2".into(),
                source_version: submission.version,
                source_digest: "older-digest".into(),
                publication_digest: "pub-old".into(),
                title: "Old".into(),
                telegram_summary: "old".into(),
                review_verdict: Some("approve".into()),
                assets_json: "[]".into(),
                verified_at: Some(5),
            })?;
            db.effect_started(
                &effect_key(&task.id, "acme/repo", PublicationTarget::Issue),
                &task,
            )?;
            Ok(())
        })?;
        let mut fake = Fake::new();
        fake.fail_scan = true;
        let error = publish_with(
            &rt,
            &task,
            &submission,
            submission.version,
            &submission.source_digest,
            None,
            &mut fake,
        )
        .unwrap_err();
        assert!(diagnostics::is_uncertain_message(&format!("{error:#}")));
        assert_eq!(fake.creates, 0);
        assert_eq!(fake.updates, 0);
        let facts = rt.store.read(|db| diagnostics::delivery_facts(db, &task))?;
        assert!(facts["current_verified"].is_null());
        assert_eq!(facts["history"][0]["source_digest"], "older-digest");
        assert_eq!(facts["history"][0]["current"], false);
        Ok(())
    }
}
