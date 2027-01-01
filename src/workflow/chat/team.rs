//! A chat keeps only the selected identities. Each named assistant owns its
//! original instructions independently of later changes to the source chat.
use super::*;
use crate::workflow::config;
use std::collections::HashSet;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Member {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) direct: bool,
}

impl Member {
    pub(super) fn allows(&self, name: &str) -> bool {
        if self.direct
            && matches!(
                name,
                "delegate_task"
                    | "task_status"
                    | "task_cancel"
                    | "thread_list"
                    | "thread_read"
                    | "thread_send"
            )
        {
            return false;
        }
        crate::workflow::capabilities::allowed(self.tools.as_ref(), name)
    }

    // Direct invitations disable delegation. Use the same frozen native tool
    // permissions as the scheduler, including defaults for older members.
    fn invitation_access(&self) -> &'static str {
        if self.allows("bash") {
            "shell"
        } else if self.allows("write") || self.allows("edit") {
            "write"
        } else if ["read", "grep", "find", "ls"]
            .iter()
            .any(|tool| self.allows(tool))
        {
            "read_only"
        } else {
            "reply"
        }
    }

    pub(super) fn digest(&self) -> String {
        crate::settings::digest(&json!(self))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Team {
    pub(super) name: String,
    pub(super) roles: Vec<Member>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    library: bool,
    pub(super) digest: String,
}

impl Team {
    fn digest(name: &str, roles: &[Member], library: bool) -> String {
        if library {
            crate::settings::digest(&json!([name, roles, "library"]))
        } else {
            // Preserve the original digest format for saved template teams.
            crate::settings::digest(&json!([name, roles]))
        }
    }

    pub(super) fn select(
        snapshot: &Value,
        ids: &[String],
        library_project: Option<&Path>,
    ) -> Result<Self> {
        let library = library_project.is_some();
        let definition = config::definition(snapshot)?;
        ensure!(
            !ids.is_empty(),
            "Select at least one role or clear the team."
        );
        let mut seen = HashSet::new();
        let mut roles = Vec::new();
        for id in ids {
            ensure!(seen.insert(id), "Duplicate chat role {id:?}.");
            let role = definition["roles"]
                .get(id)
                .with_context(|| format!("Unknown chat role {id:?}."))?;
            // Reply templates can omit tools because their workflow runs tool-free.
            // In chat, omission would instead enable every optional tool.
            let tools = if definition["outcome"] == "reply" {
                Some(json!({}))
            } else {
                role.get("tools").cloned()
            };
            ensure!(!library || tools.is_some(), "Missing library role tools.");
            roles.push(Member {
                id: id.clone(),
                name: role["name"].as_str().unwrap_or(id).into(),
                description: role["description"].as_str().map(str::to_owned),
                prompt: string(role, "prompt")?.into(),
                model: role["model"]
                    .as_str()
                    .filter(|_| library)
                    .map(str::to_owned),
                thinking: role["thinking"]
                    .as_str()
                    .filter(|_| library)
                    .map(str::to_owned),
                tools,
                direct: false,
            });
        }
        if let Some(repo) = library_project {
            Self::freeze_aliases(repo, &mut roles)?;
        }
        let name = string(definition, "name")?.to_owned();
        let digest = Self::digest(&name, &roles, library);
        Ok(Self {
            name,
            roles,
            library,
            digest,
        })
    }

    fn freeze_aliases(repo: &Path, roles: &mut [Member]) -> Result<()> {
        // Read one project configuration for the whole selection. Empty selectors
        // follow chat and explicit provider/model selectors need no project profiles.
        let mut profiles = None;
        for role in roles {
            let Some(alias) = role.model.as_deref().filter(|name| !name.contains('/')) else {
                continue;
            };
            let invalid = || {
                format!(
                    "角色「{}」无法解析模型「{alias}」。请填写完整的 provider/model 或有效的项目别名，并确认别名指向完整的 provider/model。",
                    role.name
                )
            };
            if profiles.is_none() {
                profiles = rpc::chat_settings(repo, Some(alias))?.map(|cfg| cfg.agents());
            }
            let profile = profiles
                .as_ref()
                .and_then(|all| all.get(alias))
                .with_context(invalid)?;
            let model = profile["model"]
                .as_str()
                .filter(|name| {
                    name.contains('/')
                        && name.split('/').all(|part| !part.is_empty())
                        && !name.chars().any(char::is_whitespace)
                })
                .with_context(invalid)?;
            role.model = Some(model.to_owned());
            if role.thinking.is_none() {
                role.thinking = profile["thinking"].as_str().map(str::to_owned);
            }
        }
        Ok(())
    }

    pub(super) fn roster(&self) -> Vec<Value> {
        self.roles
            .iter()
            .map(|member| {
                let mut role = json!({"id":member.id,"name":member.name});
                if let Some(description) = &member.description {
                    role["description"] = json!(description);
                }
                role
            })
            .collect()
    }

    pub(super) fn summary(&self) -> Value {
        let mut roles = self.roster();
        for (item, role) in roles.iter_mut().zip(&self.roles) {
            item["access"] = json!(role.invitation_access());
            if let Some(model) = &role.model {
                item["model"] = json!(model);
            }
            if let Some(thinking) = &role.thinking {
                item["thinking"] = json!(thinking);
            }
        }
        json!({"name":self.name,"roles":roles,"library":self.library,"digest":self.digest})
    }
}

impl Thread {
    pub(super) fn require_idle(&self, db: &Db<'_>) -> Result<()> {
        let busy: bool = db.scalar(
                    "SELECT EXISTS(SELECT 1 FROM metadata m LEFT JOIN tasks t ON t.id=json_extract(m.value,'$.task_id')
                     WHERE m.key GLOB 'chat_thread:*' AND json_extract(m.value,'$.owner')=?
                     AND (json_extract(m.value,'$.active_run') IS NOT NULL
                        OR json_extract(m.value,'$.decision') IS NOT NULL
                        OR EXISTS(SELECT 1 FROM json_each(m.value,'$.inbox') msg
                            WHERE json_extract(msg.value,'$.role') IN ('user','task','agent'))
                        OR t.phase IN ('pending','running','waiting')))", [&self.thread_id])?;
        ensure!(
            !busy,
            "Finish pending chat work before changing or inviting the team."
        );

        Ok(())
    }

    pub(super) fn check_identity(&self, db: &Db<'_>) -> Result<()> {
        if let Some(id) = &self.task_id {
            let role = self.member.as_ref().map(|m| m.id.as_str());
            let digest = self.member.as_ref().map(Member::digest);
            ensure!(
                self.team.is_none()
                    && self.owner != self.thread_id
                    && db.scalar::<bool>(
                        "SELECT EXISTS(SELECT 1 FROM tasks t
                         JOIN metadata parent ON parent.key='chat_thread:' || json_extract(t.data,'$.source_thread')
                         WHERE t.id=?1 AND t.source='chat'
                         AND json_extract(t.data,'$.thread_id')=?2
                         AND json_extract(t.spec,'$.role') IS ?3
                         AND json_extract(t.data,'$.member_digest') IS ?4
                         AND json_extract(parent.value,'$.owner')=?5
                         AND json_extract(parent.value,'$.thread_id')=json_extract(t.data,'$.source_thread')
                         AND json_extract(parent.value,'$.task_id') IS t.parent_id
                         AND (t.parent_id IS NOT NULL OR json_extract(t.data,'$.source_thread')=?5))",
                        params![id, self.thread_id, role, digest, self.owner],
                    )?,
                "Mismatched assistant identity."
            );
        } else {
            ensure!(
                self.member.is_none() && self.owner == self.thread_id,
                "Invalid chat owner."
            );
            if let Some(team) = &self.team {
                ensure!(
                    team.digest == Team::digest(&team.name, &team.roles, team.library),
                    "Mismatched chat team."
                );
            }
        }
        Ok(())
    }
}

impl Chat {
    pub(super) fn set_team(
        &self,
        thread: Option<&str>,
        selection: Option<(&Value, &[String])>,
    ) -> Result<Value> {
        let team = selection
            .map(|(snapshot, ids)| Team::select(snapshot, ids, None))
            .transpose()?;
        self.save_team(thread, team)
    }

    pub(super) fn save_team(&self, thread: Option<&str>, team: Option<Team>) -> Result<Value> {
        let owner = thread.map(str::to_owned).unwrap_or_else(id);
        let _guard = self.store.lock(&owner)?;
        let snapshot = self.store.write(|db| {
            let mut root = if thread.is_some() {
                let root = Thread::root(db, &owner)?;
                root.require_idle(db)?;
                root
            } else {
                Thread::create(db, &self.repo, owner.clone())?
            };
            root.team = team;
            root.save(db)?;
            root_snapshot(db, &owner)
        })?;
        Ok(project_history(&self.repo, &self.home, &owner, snapshot))
    }
}

/// Apply selected library roles and their resolved model and tool preferences without starting Pi.
pub fn set_library_team(
    repo: &Path,
    thread: Option<&str>,
    snapshot: &Value,
    ids: &[String],
) -> Result<Value> {
    let chat = Chat::open(repo)?;
    let team = Team::select(snapshot, ids, Some(&chat.repo))?;
    chat.save_team(thread, Some(team))
}

/// Save or clear an ordinary conversation's team without driving Pi or recovery.
/// Pass a resolved workflow snapshot and the explicitly selected role IDs.
pub fn set_team(
    repo: &Path,
    thread: Option<&str>,
    selection: Option<(&Value, &[String])>,
) -> Result<Value> {
    Chat::open(repo)?.set_team(thread, selection)
}
