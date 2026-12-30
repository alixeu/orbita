use anyhow::{Context, Result, ensure};
use orbita_app::{chat::Chat, engine::workflows::Workflow};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::{avatars, model::studio::Design};

/// App-only data belongs to a copy, never to its executable definition.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CopyDetails {
    faces: HashMap<String, usize>,
    brief: String,
    original: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    project: Option<PathBuf>,
    projects: Vec<PathBuf>,
    folded: std::collections::BTreeSet<PathBuf>,
    sidebar_hidden: bool,
    imports: BTreeMap<String, String>,
    copies: BTreeMap<String, CopyDetails>,
    chats: BTreeMap<PathBuf, Vec<String>>,
    chat_titles: BTreeMap<PathBuf, BTreeMap<String, String>>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

// Lock the stable directory because writes replace the file by rename.
pub fn lock_folder(folder: &Path) -> Result<fs::File> {
    fs::create_dir_all(folder)?;
    let lock = fs::File::open(folder)?;
    lock.try_lock()
        .context("无法锁定目录，其他窗口可能正在保存。")?;
    Ok(lock)
}

pub struct LibraryWrite {
    _lock: fs::File,
}

pub struct Library {
    root: PathBuf,
    prefs: Preferences,
    // Guard against clobbering a second window’s newer metadata or imports.
    prefs_image: Option<Vec<u8>>,
    active: Option<String>,
    pub project_root: Option<PathBuf>,
    pub workflow: Option<Workflow>,
}

impl Library {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn open(root: PathBuf) -> Result<Self> {
        let path = root.join("library.json");
        let prefs_image = path.try_exists()?.then(|| fs::read(path)).transpose()?;
        let prefs: Preferences = prefs_image
            .as_deref()
            .map(serde_json::from_slice)
            .transpose()?
            .unwrap_or_default();
        // A saved copy is opened explicitly. Stale files must not block chat at launch.
        let project_root = prefs
            .project
            .as_deref()
            .and_then(|dir| orbita_app::engine::locate_root(dir).ok());
        Ok(Self {
            root,
            prefs,
            prefs_image,
            project_root,
            active: None,
            workflow: None,
        })
    }

    pub fn project(&self) -> Option<&Path> {
        self.prefs.project.as_deref()
    }

    pub fn choose_project(&mut self, path: PathBuf) -> Result<()> {
        let mut prefs = self.prefs.clone();
        let path = path.canonicalize()?;
        ensure!(path.is_dir(), "请选择项目目录。");
        prefs.projects = self.projects();
        prefs.projects.retain(|p| p != &path);
        prefs.projects.insert(0, path.clone());
        prefs.project = Some(path.clone());
        self.persist(prefs)?;
        self.project_root = orbita_app::engine::locate_root(&path).ok();
        Ok(())
    }

    pub fn projects(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for path in self
            .prefs
            .project
            .iter()
            .chain(&self.prefs.projects)
            .chain(self.prefs.chats.keys())
        {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        paths
    }

    pub fn folded(&self, path: &Path) -> bool {
        self.prefs.folded.contains(path)
    }

    pub fn fold_project(&mut self, path: &Path, folded: bool) -> Result<()> {
        ensure!(self.projects().iter().any(|p| p == path), "项目已更改。");
        let mut prefs = self.prefs.clone();
        if folded {
            prefs.folded.insert(path.to_owned());
        } else {
            prefs.folded.remove(path);
        }
        self.persist(prefs)
    }

    pub fn sidebar_hidden(&self) -> bool {
        self.prefs.sidebar_hidden
    }

    pub fn toggle_sidebar(&mut self) -> Result<()> {
        let mut prefs = self.prefs.clone();
        prefs.sidebar_hidden = !prefs.sidebar_hidden;
        self.persist(prefs)
    }

    pub fn recent(&self) -> &[String] {
        self.project()
            .and_then(|dir| self.prefs.chats.get(dir))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn chat_title(&self, id: &str) -> Option<&str> {
        self.prefs
            .chat_titles
            .get(self.project()?)?
            .get(id)
            .map(String::as_str)
    }

    pub fn remember(&mut self, chat: &Chat, guard: Option<LibraryWrite>) -> Result<()> {
        let id = &chat.id;
        let dir = self.project().context("Missing chat directory")?.to_owned();
        let mut prefs = self.prefs.clone();
        let list = prefs.chats.entry(dir.clone()).or_default();
        list.retain(|v| v != id);
        list.insert(0, id.to_owned());
        list.truncate(30);
        let titles = prefs.chat_titles.entry(dir).or_default();
        titles.retain(|key, _| list.contains(key));
        // A team's temporary label lasts only until the first user message.
        let title = if chat.messages.is_empty() {
            chat.team.as_ref().and_then(|team| team["name"].as_str())
        } else {
            chat.messages
                .iter()
                .find(|m| m.author == "user" && m.request_id.is_none() && !m.text.trim().is_empty())
                .map(|message| message.text.as_str())
        };
        let title = title.map(orbita::pi::sessions::display_text);
        if let Some(line) = title.as_deref().and_then(|text| text.trim().lines().next()) {
            let title = if chat.messages.is_empty() {
                let name = line.chars().take(55).collect::<String>();
                let short_id = id.chars().take(6).collect::<String>();
                format!("{short_id} · {name}")
            } else {
                line.chars().take(64).collect()
            };
            titles.insert(id.clone(), title);
        } else if chat.messages.is_empty() {
            titles.remove(id);
        }
        match guard {
            Some(guard) => self.persist_locked(prefs, guard),
            None => self.persist(prefs),
        }
    }

    pub fn title(&self) -> &str {
        self.workflow.as_ref().map_or("工作流库", |w| &w.name)
    }

    pub fn choices(&self) -> Vec<(&str, &str)> {
        self.prefs
            .imports
            .iter()
            .map(|(key, title)| (key.as_str(), title.as_str()))
            .collect()
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn path_for(&self, key: &str) -> Result<PathBuf> {
        ensure!(
            self.prefs.imports.contains_key(key) && Uuid::parse_str(key).is_ok(),
            "找不到所选工作流。"
        );
        Ok(self.root.join("Workflows").join(format!("{key}.json")))
    }

    pub fn select(&mut self, key: &str) -> Result<()> {
        let workflow = Workflow::read_copy(&self.path_for(key)?)?;
        self.select_copy(key, workflow)
    }

    /// A thumbnail can predate a save. Verify the actual copy before changing
    /// the selection, then open the very same bytes that passed the check.
    pub fn select_recording(&mut self, key: &str, digest: &str) -> Result<bool> {
        self.ensure_current()?;
        let path = self.path_for(key)?;
        if !path.try_exists()? {
            return Ok(false);
        }
        let workflow = Workflow::read_copy(&path)?;
        if workflow.copy_digest() != Some(digest) {
            return Ok(false);
        }
        self.select_copy(key, workflow)?;
        Ok(true)
    }

    fn select_copy(&mut self, key: &str, workflow: Workflow) -> Result<()> {
        let mut prefs = self.prefs.clone();
        prefs.index_copy(key, &workflow);
        if prefs.imports != self.prefs.imports || prefs.copies != self.prefs.copies {
            self.persist(prefs)?;
        }
        self.active = Some(key.to_owned());
        self.workflow = Some(workflow);
        Ok(())
    }

    pub fn design(&self, key: &str) -> Result<Design> {
        let flow = Workflow::read_copy(&self.path_for(key)?)?;
        Ok(self.project_design(key, &flow))
    }

    // Portrait-only edits do not affect a workflow's executable digest.
    pub fn selected_preview_matches(&self, digest: &str, faces: &HashMap<String, usize>) -> bool {
        self.workflow.as_ref().and_then(Workflow::copy_digest) == Some(digest)
            && self
                .active()
                .and_then(|key| self.prefs.copies.get(key))
                .is_some_and(|copy| &copy.faces == faces)
    }

    /// Project the graph and its grouping key from the same saved revision.
    pub fn preview(&self, key: &str) -> Result<(String, Design)> {
        let saved;
        let flow = if self.active() == Some(key) {
            self.workflow.as_ref().context("请先打开工作流。")?
        } else {
            saved = Workflow::read_copy(&self.path_for(key)?)?;
            &saved
        };
        let digest = flow.copy_digest().context("模板缺少定义摘要。")?;
        Ok((digest.to_owned(), self.project_design(key, flow)))
    }

    /// Preflight and Start use the same in-memory definition that the user
    /// selected. A later edit of its source file cannot change its authority.
    pub fn selected_design(&self) -> Result<Design> {
        let key = self.active().context("请选择已保存的模板。")?;
        let flow = self.workflow.as_ref().context("请先打开工作流。")?;
        Ok(self.project_design(key, flow))
    }

    fn project_design(&self, key: &str, flow: &Workflow) -> Design {
        let mut draft = Design::new(flow.definition().clone());
        let details = self.prefs.copies.get(key);
        if let Some(details) = details {
            draft.brief = details.brief.clone();
            draft.original = details.original.clone();
        }
        for role in &flow.roles {
            let face = details
                .and_then(|d| d.faces.get(&role.id))
                .copied()
                .filter(|i| *i < avatars::COUNT)
                .unwrap_or_else(|| avatars::pick(draft.faces.values().copied(), None));
            draft.faces.insert(role.id.clone(), face);
        }
        draft
    }

    /// A stale editor must never overwrite a newer library or advanced edit.
    pub fn save_design(
        &mut self,
        previous: Option<(&str, &Design)>,
        design: &Design,
    ) -> Result<Design> {
        let workflow = design.validate()?;
        let key = if let Some((key, expected)) = previous {
            ensure!(
                &self.design(key)? == expected,
                "原模板已更改。请复制当前草稿另存，避免覆盖。"
            );
            key.to_owned()
        } else {
            Uuid::new_v4().to_string()
        };
        let mut prefs = self.prefs.clone();
        let mut saved = design.clone();
        saved.raw = workflow.definition().clone();
        saved.faces = workflow
            .roles
            .iter()
            .map(|role| (role.id.clone(), design.face(&role.id)))
            .collect();
        prefs.copies.insert(
            key.clone(),
            CopyDetails {
                faces: saved.faces.clone(),
                brief: saved.brief.clone(),
                original: saved.original.clone(),
            },
        );
        self.publish_copy(key, workflow, prefs, previous.is_some())?;
        Ok(saved)
    }

    pub fn create(&mut self, workflow: Workflow) -> Result<()> {
        let key = Uuid::new_v4().to_string();
        self.publish_copy(key, workflow, self.prefs.clone(), false)
    }

    fn publish_copy(
        &mut self,
        key: String,
        workflow: Workflow,
        mut prefs: Preferences,
        replace: bool,
    ) -> Result<()> {
        use std::io::Write;
        let path = self.root.join("Workflows").join(format!("{key}.json"));
        let backup = if replace {
            let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
            file.write_all(&fs::read(&path)?)?;
            file.as_file().sync_all()?;
            Some(file)
        } else {
            ensure!(!path.try_exists()?, "模板文件已存在。");
            None
        };
        prefs.index_copy(&key, &workflow);
        workflow.save(&path)?;
        let result = Workflow::read_copy(&path).and_then(|published| {
            ensure!(
                published.definition() == workflow.definition(),
                "模板校验失败。"
            );
            self.persist(prefs)?;
            Ok(published)
        });
        let published = match result {
            Ok(value) => value,
            Err(error) => {
                if let Some(file) = backup {
                    file.persist(&path).context("恢复工作流模板失败。")?;
                } else {
                    fs::remove_file(path)?;
                }
                return Err(error);
            }
        };
        self.active = Some(key);
        self.workflow = Some(published);
        Ok(())
    }

    pub fn delete(&mut self, key: &str) -> Result<()> {
        let path = self.path_for(key)?;
        let mut prefs = self.prefs.clone();
        prefs.imports.remove(key);
        prefs.copies.remove(key);
        let previous = self.prefs.clone();
        self.persist(prefs)?;
        if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            self.persist(previous)?;
            return Err(error.into());
        }
        if self.active() == Some(key) {
            self.active = None;
            self.workflow = None;
        }
        Ok(())
    }
}

impl Preferences {
    fn index_copy(&mut self, key: &str, workflow: &Workflow) {
        self.imports.insert(key.into(), workflow.name.clone());
        let faces = &mut self.copies.entry(key.into()).or_default().faces;
        let mut used = workflow
            .roles
            .iter()
            .filter_map(|role| faces.get(&role.id).copied())
            .collect::<Vec<_>>();
        for role in &workflow.roles {
            if faces.get(&role.id).is_some_and(|&i| i < avatars::COUNT) {
                continue;
            }
            let portrait = avatars::pick(used.iter().copied(), None);
            used.push(portrait);
            faces.insert(role.id.clone(), portrait);
        }
    }
}

impl Library {
    // Match the frozen definition without changing the selected copy.
    fn recording_copy(&self, flow: &Workflow) -> Option<&CopyDetails> {
        if let Some(current) = &self.workflow
            && current.definition() == flow.definition()
            && let Some(details) = self.active().and_then(|key| self.prefs.copies.get(key))
        {
            return Some(details);
        }
        // The journal has no copy ID. The ordered index gives duplicate copies
        // a stable tie-breaker. Normalize inline copies without resolving files.
        self.prefs.imports.iter().find_map(|(key, title)| {
            if title != &flow.name {
                return None;
            }
            let details = self.prefs.copies.get(key)?;
            let text = fs::read_to_string(self.path_for(key).ok()?).ok()?;
            let candidate = Workflow::from_text(&text).ok()?;
            (candidate.definition() == flow.definition()).then_some(details)
        })
    }

    /// Called at run replacement, never in a render pass.
    pub fn recording_faces(&self, flow: &Workflow) -> HashMap<String, usize> {
        let fingerprint = orbita::settings::digest(flow.definition());
        let saved = self.recording_copy(flow);
        let mut faces: HashMap<_, _> = flow
            .roles
            .iter()
            .filter_map(|role| {
                let face = saved
                    .and_then(|d| d.faces.get(&role.id))
                    .copied()
                    .filter(|i| *i < avatars::COUNT)?;
                Some((role.id.clone(), face))
            })
            .collect();
        let mut used = [false; avatars::COUNT];
        for &face in faces.values() {
            used[face] = true;
        }
        for role in &flow.roles {
            faces.entry(role.id.clone()).or_insert_with(|| {
                let start = Self::fallback_face(&fingerprint, &role.id);
                let face = (0..avatars::COUNT)
                    .map(|i| (start + i) % avatars::COUNT)
                    .find(|&i| !used[i])
                    .unwrap_or(start);
                used[face] = true;
                face
            });
        }
        faces
    }

    pub fn fallback_face(fingerprint: &str, id: &str) -> usize {
        // Fixed FNV-1a rather than a process-seeded map hasher.
        let seed = fingerprint
            .bytes()
            .chain([0])
            .chain(id.bytes())
            .fold(2166136261u32, |acc, byte| {
                (acc ^ u32::from(byte)).wrapping_mul(16777619)
            });
        seed as usize % avatars::COUNT
    }

    pub fn face(&self, id: &str) -> usize {
        if let Some(&index) = self
            .active()
            .and_then(|key| self.prefs.copies.get(key))
            .and_then(|details| details.faces.get(id))
            .filter(|&&i| i < avatars::COUNT)
        {
            return index;
        }
        Self::fallback_face(self.active().unwrap_or_default(), id)
    }

    pub fn begin_team_save(&self) -> Result<LibraryWrite> {
        let guard = LibraryWrite {
            _lock: lock_folder(&self.root)?,
        };
        self.ensure_current()?;
        Ok(guard)
    }

    fn ensure_current(&self) -> Result<()> {
        let path = self.root.join("library.json");
        let current = path.try_exists()?.then(|| fs::read(&path)).transpose()?;
        ensure!(
            current == self.prefs_image,
            "工作流库已在其他窗口更改。当前修改尚未保存，请先保留草稿并重新打开。"
        );
        Ok(())
    }

    fn persist(&mut self, prefs: Preferences) -> Result<()> {
        let guard = LibraryWrite {
            _lock: lock_folder(&self.root)?,
        };
        self.persist_locked(prefs, guard)
    }

    fn persist_locked(&mut self, prefs: Preferences, _guard: LibraryWrite) -> Result<()> {
        use std::io::Write;
        let bytes = serde_json::to_vec_pretty(&prefs)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        self.ensure_current()?;
        temp.persist(self.root.join("library.json"))?;
        self.prefs_image = Some(bytes);
        self.prefs = prefs;
        Ok(())
    }
}
