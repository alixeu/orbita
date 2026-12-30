use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Bot, Poll, UPDATES, Update, rejection, retry_after, token};
use crate::store::{Store, private_directory};
use crate::{now, positive_id, state, string};

pub(super) const BOT_BINDING: &str = "telegram:bot-binding";

impl Bot<'_> {
    pub(super) fn sync(&self, credential: &str) -> Result<Value> {
        let id: i64 = credential
            .split_once(':')
            .context("Invalid bot token.")?
            .0
            .parse()?;
        ensure!(id > 0, "Invalid Telegram bot identity.");
        let directory = self.rt.state_home.join("telegram").join(id.to_string());
        private_directory(&directory)?;
        let Some(lock) = state::try_runtime_lock(&directory)? else {
            // Other project runners still need the identity to process this bot's work.
            self.rt.telegram_bot.store(id, Ordering::Release);
            return Ok(json!({"polling":false}));
        };
        let result = self.sync_locked(&directory, credential, id);
        // Release explicitly so a concurrent fork cannot prolong the lock until it execs.
        lock.unlock()?;
        result
    }

    fn sync_locked(&self, directory: &Path, credential: &str, id: i64) -> Result<Value> {
        let store = Store::open_inbox(directory)?;
        let retry_at = store.meta("telegram:retry_at")?.as_i64();
        if let Some(at) = retry_at.filter(|at| *at > now()) {
            self.rt.telegram_bot.store(id, Ordering::Release);
            return Ok(json!({"polling":false,"retry_at":at}));
        }
        let result = self.poll_projects(&store, credential, id);
        if let Some(delay) = result.as_ref().err().and_then(retry_after) {
            store.set_meta("telegram:retry_at", &json!(now().saturating_add(delay)))?;
        }
        result
    }

    fn poll_projects(&self, store: &Store, credential: &str, id: i64) -> Result<Value> {
        let peers = state::projects_in(&self.rt.state_home)?
            .into_iter()
            .filter(|project| !project.paused && project.state_dir != self.rt.store.directory)
            .filter_map(|project| project.open_in(self.rt.state_home.clone()).ok())
            .filter(|runtime| {
                runtime.settings.telegram.as_ref().is_some_and(|cfg| {
                    let same_bot = if cfg.token_file.is_some() || cfg.machine_default {
                        token(cfg).is_ok_and(|value| value == credential)
                    } else {
                        // Another process can have a different ORBITA_TELEGRAM_TOKEN.
                        runtime
                            .store
                            .meta(BOT_BINDING)
                            .ok()
                            .and_then(|value| value.as_i64())
                            == Some(id)
                    };
                    same_bot && runtime.telegram_guard().is_ok()
                })
            })
            .collect::<Vec<_>>();
        self.sync_projects(store, peers.iter(), id)
    }

    pub(super) fn sync_projects<'a>(
        &'a self,
        store: &Store,
        peers: impl IntoIterator<Item = &'a crate::Runtime>,
        expected_id: i64,
    ) -> Result<Value> {
        let me = self.call("getMe", json!({}))?;
        let id = positive_id(&me["id"]).context("Invalid Telegram bot identity.")?;
        ensure!(expected_id == id, "Unexpected Telegram bot identity.");
        let username = string(&me, "username")?;
        self.rt.store.set_meta(BOT_BINDING, &json!(id))?;
        let bots = std::iter::once(self.rt)
            .chain(peers)
            .map(|rt| Bot {
                rt,
                transport: self.transport,
            })
            .collect::<Vec<_>>();
        let mut projects = Vec::with_capacity(bots.len());
        for bot in &bots {
            let project = Poll::new(bot, id, username)?;
            bot.rt.store.write(|db| {
                db.execute(
                    "UPDATE telegram_work SET state='done',data=json_set(data,'$.error','Telegram binding changed')
                     WHERE state='queued' AND (bot_id<>?1 OR chat_id<>?2 OR operator_id NOT IN (SELECT value FROM json_each(?3)))",
                    rusqlite::params![id, project.cfg.chat_id, json!(project.cfg.operators)],
                )?;
                Ok(())
            })?;
            bot.rt.telegram_bot.store(id, Ordering::Release);
            projects.push(project);
        }
        projects.sort_by(|a, b| {
            a.project_name()
                .cmp(b.project_name())
                .then(a.project_id().cmp(b.project_id()))
        });
        Gateway {
            store,
            projects,
            bot: self,
            id,
            username,
            cursor: format!("telegram:updates:{id}"),
        }
        .sync()
    }
}

fn offset(cursor: &Value) -> i64 {
    // Telegram updates expire after 24 hours and the next identifier can later restart lower.
    if now().saturating_sub(cursor["at"].as_i64().unwrap_or(0)) < 86400 {
        cursor["next"].as_i64().unwrap_or(0)
    } else {
        0
    }
}

pub(super) struct Gateway<'a> {
    pub(super) store: &'a Store,
    projects: Vec<Poll<'a>>,
    bot: &'a Bot<'a>,
    pub(super) id: i64,
    pub(super) username: &'a str,
    cursor: String,
}

impl Gateway<'_> {
    fn sync(&self) -> Result<Value> {
        let mut chats = BTreeSet::new();
        for project in &self.projects {
            if chats.insert(project.cfg.chat_id) {
                project.deliver_from(self.store)?;
            }
            project.deliver()?;
        }
        let mut next = offset(&self.store.meta(&self.cursor)?);
        let updates = self.bot.call(
            "getUpdates",
            json!({"offset":next,"timeout":0,"limit":50,"allowed_updates":UPDATES}),
        )?;
        let updates = updates.as_array().context("Invalid Telegram updates.")?;
        for raw in updates {
            let id = raw["update_id"]
                .as_i64()
                .filter(|id| (0..i64::MAX).contains(id))
                .context("Invalid Telegram update ID.")?;
            if id < next {
                continue;
            }
            self.bot.rt.telegram_guard()?;
            let update = Update { id, raw };
            self.route(update)?;
            next = id + 1;
            if offset(&self.store.meta(&self.cursor)?) < next {
                self.store
                    .set_meta(&self.cursor, &json!({"next":next,"at":now()}))?;
            }
            // Project operations commit first with their own receipt and update ID. If the
            // shared cursor write fails, replay skips that already committed operation.
            for project in &self.projects {
                if project.cfg.chat_id == message(update)["chat"]["id"].as_i64().unwrap_or(0) {
                    project.deliver()?;
                    project.deliver_from(self.store)?;
                }
            }
        }
        let mut sent = 0;
        let mut work_sent = 0;
        let mut digests_sent = 0;
        let mut github_notices_sent = 0;
        let mut document_notices_sent = 0;
        let mut rejected = None;
        let at = chrono::Local::now();
        for project in &self.projects {
            let result = (|| -> Result<_> {
                Ok((
                    project.flush_questions()?,
                    project.deliver_work()?,
                    project.deliver_digest(&at)?,
                    project.deliver_github_notices()?,
                    project.deliver_document_notices()?,
                ))
            })();
            match result {
                Ok((questions, work, digest, notices, documents)) => {
                    sent += questions;
                    work_sent += work;
                    digests_sent += digest;
                    github_notices_sent += notices;
                    document_notices_sent += documents;
                }
                Err(error) if rejection(&error).is_some() => {
                    // Continue sending to the other projects after Telegram rejects one chat.
                    rejected.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(error) = rejected {
            return Err(error);
        }
        Ok(
            json!({"updates":updates.len(),"questions_sent":sent,"work_receipts_sent":work_sent,"digests_sent":digests_sent,"github_notices_sent":github_notices_sent,"document_notices_sent":document_notices_sent}),
        )
    }

    fn route(&self, update: Update<'_>) -> Result<()> {
        let message = message(update);
        let query = &update.raw["callback_query"];
        let sender = if query.is_null() {
            &message["from"]
        } else {
            &query["from"]
        };
        let Some(actor) = super::human(sender) else {
            return self.ack_callback(update);
        };
        let allowed: Vec<_> = self
            .projects
            .iter()
            .filter(|project| project.actor(sender, message) == Some(actor))
            .collect();
        let Some(&ui) = allowed.first() else {
            return self.ack_callback(update);
        };
        let action = query["data"].as_str();
        let reply = &message["reply_to_message"];
        let reference = if query.is_null() { reply } else { message };
        if !reference.is_null() && !action.is_some_and(|data| data.starts_with("p:")) {
            for project in &allowed {
                if project.owns_reference(reference, message, actor, action)? {
                    return project.dispatch(update);
                }
            }
        }
        self.intake(ui, &allowed, update, actor)
    }

    fn ack_callback(&self, update: Update<'_>) -> Result<()> {
        if let Some(id) = update.raw["callback_query"]["id"].as_str()
            && let Err(error) = self
                .bot
                .call("answerCallbackQuery", json!({"callback_query_id":id}))
        {
            rejection(&error).ok_or(error)?;
        }
        Ok(())
    }
}

pub(super) fn message(update: Update<'_>) -> &Value {
    if update.raw["callback_query"].is_null() {
        &update.raw["message"]
    } else {
        &update.raw["callback_query"]["message"]
    }
}

impl Poll<'_> {
    pub(super) fn project_id(&self) -> &str {
        &self.bot.rt.project_id
    }

    pub(super) fn project_name(&self) -> &str {
        self.bot
            .rt
            .settings
            .github
            .as_ref()
            .map(|cfg| cfg.repository.as_str())
            .or_else(|| self.bot.rt.root.file_name().and_then(|name| name.to_str()))
            .unwrap_or("本机项目")
    }

    pub(super) fn processed(&self, update: Update<'_>) -> Result<bool> {
        Ok(offset(&self.meta(&self.cursor)?) > update.id)
    }

    pub(super) fn dispatch(&self, update: Update<'_>) -> Result<()> {
        if self.processed(update)? {
            return Ok(());
        }
        if update.raw["callback_query"].is_null() {
            self.receive(update)
        } else {
            self.choose(update)
        }
    }
}
