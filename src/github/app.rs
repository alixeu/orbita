use std::{os::unix::fs::MetadataExt, process::Command, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use super::{Github, epoch};
use crate::{now, positive_id, process::run, settings::IssueAppSettings, string};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum AppScope {
    Issues,
    Pulls,
    Contents,
    Discussions,
    Projects,
}

impl AppScope {
    fn permission(self) -> &'static str {
        match self {
            Self::Issues => "issues",
            Self::Pulls => "pull_requests",
            Self::Contents => "contents",
            Self::Discussions => "discussions",
            Self::Projects => "organization_projects",
        }
    }
}

pub(crate) struct AppToken {
    token: String,
    expires_at: i64,
}

/// A scoped token may add only GitHub's implicit metadata read permission.
pub(super) fn permissions_match(receipt: &Value, request: &Value) -> Result<bool> {
    let permissions = receipt["permissions"]
        .as_object()
        .context("Missing installation token permissions.")?;
    let expected = request["permissions"]
        .as_object()
        .expect("constructed permission map");
    Ok(expected
        .iter()
        .all(|(name, level)| permissions.get(name) == Some(level))
        && permissions.iter().all(|(name, level)| {
            expected.get(name) == Some(level) || (name == "metadata" && level == "read")
        }))
}

pub(super) fn sign_jwt(
    rt: &crate::Runtime,
    app: &IssueAppSettings,
    openssl: &mut Command,
) -> Result<String> {
    let key = std::fs::symlink_metadata(&app.key_file).context("Open GitHub App key_file.")?;
    ensure!(
        key.is_file() && key.mode() & 0o077 == 0,
        "GitHub App key_file must be a regular file accessible only to its owner."
    );
    let stamp = now();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
        &json!({"iat": stamp - 60, "exp": stamp + 300, "iss": app.app_id.to_string()}),
    )?);
    let signed = format!("{header}.{claims}");
    openssl
        .args(["dgst", "-sha256", "-sign"])
        .arg(&app.key_file);
    let output = run(
        openssl,
        Some(signed.as_bytes()),
        Duration::from_secs(10),
        4096,
        Some(&rt.stop),
    )?;
    ensure!(
        output.status.success() && !output.stdout.is_empty(),
        "Could not sign the GitHub App JWT with key_file."
    );
    Ok(format!(
        "{signed}.{}",
        URL_SAFE_NO_PAD.encode(output.stdout)
    ))
}

impl Github<'_> {
    pub(super) fn issue_actor(&self, binding: &Value) -> Option<i64> {
        self.rt
            .settings
            .issue_app
            .as_ref()
            .map(|app| app.bot_id)
            .or_else(|| {
                if self.cfg.require_app_writes {
                    None
                } else {
                    positive_id(&binding["actor"])
                }
            })
    }

    pub(super) fn writer(&self, scope: AppScope, binding: &Value) -> Option<i64> {
        if self.cfg.require_app_writes || scope == AppScope::Issues {
            self.issue_actor(binding)
        } else {
            positive_id(&binding["actor"])
        }
    }

    pub(super) fn write_token(&self, scope: AppScope) -> Result<Option<String>> {
        let app = self.rt.settings.issue_app.as_ref();
        if !self.cfg.require_app_writes && (scope != AppScope::Issues || app.is_none()) {
            return Ok(None);
        }
        let app = app.context("Configure github-app.toml to enable GitHub App writes.")?;
        let mut cache = self.rt.app_tokens.lock().unwrap();
        if cache
            .get(&scope)
            .is_none_or(|entry| entry.expires_at <= now() + 60)
        {
            cache.insert(scope, self.mint_token(app, scope)?);
        }
        Ok(Some(cache[&scope].token.clone()))
    }

    fn app_api(
        &self,
        method: &str,
        path: &str,
        jwt: &str,
        payload: Option<&Value>,
    ) -> Result<Value> {
        let (mut curl, config) = super::api::bearer_request(method, path, jwt, payload)?;
        curl.arg("--fail");
        let output = run(
            &mut curl,
            Some(config.as_bytes()),
            Duration::from_secs(20),
            1_000_000,
            Some(&self.rt.stop),
        )?;
        ensure!(
            output.status.success(),
            "GitHub App {method} {path}: {}",
            crate::process::diagnostic(&output)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn mint_token(&self, app: &IssueAppSettings, scope: AppScope) -> Result<AppToken> {
        let permission = scope.permission();
        let jwt = sign_jwt(self.rt, app, &mut Command::new("/usr/bin/openssl"))?;
        let installed = self
            .app_api(
                "GET",
                &format!("/repos/{}/installation", self.cfg.repository),
                &jwt,
                None,
            )
            .with_context(|| {
                format!("Verify GitHub App installation for {}", self.cfg.repository)
            })?;
        let installation =
            positive_id(&installed["id"]).context("Invalid GitHub App installation ID.")?;
        ensure!(
            installed["app_id"] == app.app_id
                && installed["suspended_at"].is_null()
                && (installed["permissions"][permission] == "write"
                    || (scope == AppScope::Projects
                        && installed["permissions"][permission] == "admin")),
            "Install the configured GitHub App on this repository with {permission}: write."
        );
        let slug = string(&installed, "app_slug")?;
        ensure!(
            slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid GitHub App slug."
        );
        let login = format!("{slug}[bot]");
        let bot = self.api_path(
            "GET",
            &format!("/users/{slug}%5Bbot%5D"),
            None,
            false,
            false,
            None,
        )?;
        ensure!(
            bot["id"] == app.bot_id && bot["login"] == login && bot["type"] == "Bot",
            "GitHub App bot ID differs from github-app.toml."
        );
        let (_, repository) = self
            .cfg
            .repository
            .split_once('/')
            .context("Missing GitHub repository name.")?;
        let mut requested = json!({(permission):"write"});
        match scope {
            AppScope::Pulls => {
                // The App needs to read the base and head refs to open a PR.
                requested["contents"] = json!("read");
            }
            AppScope::Projects => requested["issues"] = json!("read"),
            _ => {}
        }
        let request = json!({"repositories":[repository], "permissions":requested});
        let receipt = self.app_api(
            "POST",
            &format!("/app/installations/{installation}/access_tokens"),
            &jwt,
            Some(&request),
        )?;
        let expires_at = epoch(string(&receipt, "expires_at")?)?;
        ensure!(
            permissions_match(&receipt, &request)? && expires_at > now() + 60,
            "GitHub returned an unusable installation token for {permission}."
        );
        Ok(AppToken {
            token: string(&receipt, "token")?.to_owned(),
            expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{digest, spec_from_text};
    use crate::store::decision_block;
    use crate::telegram::operator_reply;
    use crate::test_support::{local_runtime, with_tools};
    use std::fs;

    #[test]
    fn required_app_writes_block_missing_credentials_and_use_a_token_per_surface() -> Result<()> {
        let script = r#"#!/bin/sh
set -eu
case "${GH_TOKEN-}" in
    issues-token|pull_requests-token|contents-token|discussions-token|organization_projects-token) ;;
    *) exit 88 ;;
esac
/bin/cat >/dev/null
printf '{"data":{},"scope":"%s"}\n' "${GH_TOKEN%-token}"
"#;
        with_tools(
            "github::app::tests::required_app_writes_block_missing_credentials_and_use_a_token_per_surface",
            &[("gh", script)],
            false,
            |root| {
                let mut rt = local_runtime(
                    root,
                    "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n[github]\nrepository='test/project'\nbranch='main'\nworkflow='.github/workflows/ci.yml'\nrequired_job='test'\nrequire_app_writes=true\n",
                )?;
                let gh = Github::new(&rt)?;
                let fields = json!({});
                for (method, route) in [
                    ("POST", "/pulls"),
                    ("POST", "/issues"),
                    ("PUT", "/pulls/4/merge"),
                ] {
                    let error = gh.write(method, route, &fields).unwrap_err();
                    assert!(error.to_string().contains("github-app.toml"), "{error}");
                }
                fs::write(
                    rt.store.directory.join("github-app.toml"),
                    "[github_app]\napp_id=42\nbot_id=17\nkey_file='/unused.pem'\n",
                )?;
                rt.settings = crate::settings::Settings::load(&rt.root, &rt.store.directory)?;
                for scope in [
                    AppScope::Issues,
                    AppScope::Pulls,
                    AppScope::Contents,
                    AppScope::Discussions,
                    AppScope::Projects,
                ] {
                    rt.app_tokens.lock().unwrap().insert(
                        scope,
                        AppToken {
                            token: format!("{}-token", scope.permission()),
                            expires_at: now() + 3600,
                        },
                    );
                }
                let gh = Github::new(&rt)?;
                let binding = json!({"actor":1});
                assert_eq!(gh.writer(AppScope::Pulls, &binding), Some(17));
                assert_eq!(
                    gh.write("POST", "/pulls", &fields)?["scope"],
                    "pull_requests"
                );
                assert_eq!(
                    gh.write("POST", "/pulls/4/reviews", &fields)?["scope"],
                    "pull_requests"
                );
                assert_eq!(
                    gh.write("PUT", "/pulls/4/merge", &fields)?["scope"],
                    "contents"
                );
                assert_eq!(
                    gh.write("POST", "/issues/4/comments", &fields)?["scope"],
                    "issues"
                );
                for scope in [AppScope::Discussions, AppScope::Projects] {
                    assert!(
                        gh.graphql_with_writer(scope, "mutation {}", fields.clone())?
                            .is_object()
                    );
                }
                Ok(())
            },
        )
    }

    #[test]
    fn issue_writes_use_app_token_and_operator_replies_keep_the_cli_identity() -> Result<()> {
        let gh = r#"#!/bin/sh
set -eu
method=GET
route=
while [ "$#" -gt 0 ]; do
    case "$1" in --method) shift; method=$1 ;; /repos/*) route=$1 ;; esac
    shift
done
case "$method $route ${GH_TOKEN-}" in
    'POST /repos/test/project/issues app-token' | 'PATCH /repos/test/project/issues/comments/17 app-token') ;;
    'POST /repos/test/project/pulls '*) test "${GH_TOKEN-}" != app-token ;;
    'GET /repos/test/project/issues/1/comments?per_page=100 '*)
        test "${GH_TOKEN-}" != app-token
        /bin/cat comments
        exit ;;
    'POST /repos/test/project/issues/1/comments '*)
        test "${GH_TOKEN-}" != app-token
        /bin/cat > reply-request
        printf . >> reply-posts
        if [ -f lose-reply ]; then echo 'reply lost' >&2; exit 1; fi
        echo '{"id":20,"user":{"id":1}}'
        exit ;;
    *) echo "Unexpected route or authentication" >&2; exit 1 ;;
esac
/bin/cat >/dev/null
echo '{"id":17}'
"#;
        with_tools(
            "github::app::tests::issue_writes_use_app_token_and_operator_replies_keep_the_cli_identity",
            &[("gh", gh)],
            false,
            |root| {
                let rt = local_runtime(
                    root,
                    "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n[github]\nrepository='test/project'\nbranch='main'\nworkflow='.github/workflows/ci.yml'\nrequired_job='test'\n",
                )?;
                std::fs::write(
                    rt.store.directory.join("github-app.toml"),
                    "[github_app]\napp_id=42\nbot_id=17\nkey_file='/unused.pem'\n",
                )?;
                let mut rt = rt;
                rt.settings = crate::settings::Settings::load(&rt.root, &rt.store.directory)?;
                rt.app_tokens.lock().unwrap().insert(
                    AppScope::Issues,
                    AppToken {
                        token: "app-token".into(),
                        expires_at: now() + 3600,
                    },
                );
                let gh = Github::new(&rt)?;
                let binding = json!({"repository_id":42,"actor":1});
                assert_eq!(gh.issue_actor(&binding), Some(17));
                for (method, route) in [
                    ("POST", "/issues"),
                    ("PATCH", "/issues/comments/17"),
                    ("POST", "/pulls"),
                ] {
                    assert_eq!(gh.write(method, route, &json!({}))?["id"], 17);
                }

                let store = &rt.store;
                let spec = spec_from_text("Record the decision")?;
                let task = store.write(|db| {
                    let task = db.add_local(&spec, json!({}))?;
                    db.event(
                        "decision_answered",
                        json!({"channel":"telegram","operator_id":9}),
                        Some(&task),
                        None,
                    )?;
                    for (choice, text) in [("A", None), ("text", Some("private answer @owner"))] {
                        let task = db.get(&task.id)?;
                        let block = decision_block(
                            "plan",
                            task.revision,
                            "private question",
                            json!({"A":"private choice"}),
                            "task",
                        );
                        let blocked = db.patch_task(
                            &task,
                            "blocked",
                            "decision_requested",
                            json!({"block":block}),
                            json!({}),
                        )?;
                        operator_reply(
                            db,
                            &blocked,
                            string(&block["decision"], "id")?,
                            choice,
                            text,
                            Some(9),
                        )?;
                    }
                    db.get(&task.id)
                })?;
                let no_replies = json!({"confirmed":0,"deferred":0});
                assert_eq!(gh.sync_issue_replies(&binding)?, no_replies);
                store.write(|db| {
                    let linked = db.attach_issue(&task.id, 1, &digest(&spec))?;
                    db.patch_task(&linked, "done", "fixture_done", json!({}), json!({}))
                })?;
                let events = store.task_events(&task, "decision_answered", 3)?;
                let lost = events[1]["id"].as_i64().unwrap();
                let lost_key = format!("{}:issue-reply:{lost}", task.id);
                fs::write(root.join("comments"), "[[]]")?;
                fs::write(root.join("lose-reply"), "")?;
                // Simulate a lost response on just the first write by deferring the second reply.
                let next_key = format!("issue_reply_retry:{}", events[0]["id"]);
                store.set_meta(&next_key, &json!({"next_at":now()+3600}))?;
                assert_eq!(
                    gh.sync_issue_replies(&binding)?,
                    json!({"confirmed":0,"deferred":1})
                );
                assert_eq!(store.effect(&lost_key)?.0.as_deref(), Some("sent"));
                let request: Value =
                    serde_json::from_slice(&fs::read(root.join("reply-request"))?)?;
                let body = string(&request, "body")?;
                assert!(body.contains("人工答复（需求版本 1）"));
                assert!(!body.contains("private"));
                fs::write(
                    root.join("comments"),
                    json!([[{"id":18,"user":{"id":17},"body":body},
                    {"id":19,"user":{"id":1},"body":body}]])
                    .to_string(),
                )?;
                fs::remove_file(root.join("lose-reply"))?;
                store.set_meta(&format!("issue_reply_retry:{lost}"), &json!({"next_at":0}))?;
                store.set_meta(&next_key, &json!({"next_at":0}))?;
                assert_eq!(
                    gh.sync_issue_replies(&binding)?,
                    json!({"confirmed":2,"deferred":0})
                );
                assert_eq!(store.effect(&lost_key)?.1, json!({"comment":19}));
                let request: Value =
                    serde_json::from_slice(&fs::read(root.join("reply-request"))?)?;
                let body = string(&request, "body")?;
                assert!(body.ends_with(&format!(":{}:{} -->", task.id, events[0]["id"])));
                assert!(!body.contains("private"));
                assert_eq!(gh.sync_issue_replies(&binding)?, no_replies);
                assert_eq!(fs::read(root.join("reply-posts"))?, b"..");
                Ok(())
            },
        )
    }
}
