use super::Model;
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{fs, path::Path};

const FILE: &str = "preferences.json";

#[derive(Clone, Copy, Debug)]
pub enum Preference {
    Glass,
    Sidebar,
    Text,
    Suggestions,
}

impl Preference {
    fn count(self) -> usize {
        match self {
            Self::Glass | Self::Sidebar | Self::Text => 3,
            Self::Suggestions => 2,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct State {
    glass: usize,
    sidebar: usize,
    text: usize,
    suggestions: usize,
}

impl State {
    pub(super) fn load(root: &Path) -> Self {
        let data: Value = fs::read(root.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // Recover each setting independently when upgrading or repairing a file.
        let index = |name: &str, key: Preference, default| {
            data[name]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n < key.count())
                .unwrap_or(default)
        };
        Self {
            glass: index("glass", Preference::Glass, 0),
            sidebar: index("sidebar", Preference::Sidebar, 1),
            text: index("text", Preference::Text, 1),
            suggestions: index("suggestions", Preference::Suggestions, 0),
        }
    }

    fn save(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root)?;
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        temp.as_file().sync_all()?;
        temp.persist(root.join(FILE))?;
        Ok(())
    }

    pub(super) fn get(&self, key: Preference) -> usize {
        match key {
            Preference::Glass => self.glass,
            Preference::Sidebar => self.sidebar,
            Preference::Text => self.text,
            Preference::Suggestions => self.suggestions,
        }
    }
}

impl Model {
    pub fn preference(&self, key: Preference) -> usize {
        self.preferences.get(key)
    }

    pub(super) fn set_preference(&mut self, key: Preference, index: usize) -> Result<()> {
        ensure!(index < key.count(), "Invalid preference index for {key:?}");
        let mut next = self.preferences;
        match key {
            Preference::Glass => next.glass = index,
            Preference::Sidebar => next.sidebar = index,
            Preference::Text => next.text = index,
            Preference::Suggestions => next.suggestions = index,
        }
        next.save(self.library.root())?;
        if self.preferences.suggestions != next.suggestions {
            self.discard_suggestion();
        }
        self.preferences = next;
        self.conversation.suggest = next.suggestions == 1;
        Ok(())
    }
}
