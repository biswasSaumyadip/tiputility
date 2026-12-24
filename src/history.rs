use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::Action;
use crate::retarget::Change;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// Still marked this way after a restart means the move was interrupted.
    InProgress,
    Done,
    Undone,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub when: String,
    pub title: String,
    pub action: Action,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub size: u64,
    pub linked: bool,
    pub changes: Vec<Change>,
    pub status: Status,
}

impl Entry {
    pub fn can_undo(&self) -> bool {
        self.status == Status::Done
            && (self.action == Action::Move
                || self.action == Action::StartupOff
                || self.action == Action::ServiceOff
                || self.action == Action::RemoveListing
                || self.action == Action::PermissionAllow
                || self.action == Action::PermissionDeny
                || self.action == Action::PermissionAsk
                || self.action == Action::PrivacyOn
                || self.action == Action::PrivacyOff
                || self.action == Action::DeviceForget
                || self.action == Action::FeatureOn
                || self.action == Action::FeatureOff
                || !self.changes.is_empty())
    }
}

fn file() -> PathBuf {
    crate::brand::data_dir().join("history.json")
}

pub fn load() -> Result<Vec<Entry>, String> {
    match fs::read_to_string(file()) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("History can't be read: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("History can't be read: {e}")),
    }
}

fn save(entries: &[Entry]) -> Result<(), String> {
    let path = file();
    let temp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(path.parent().expect("history has a parent"))?;
        fs::write(&temp, serde_json::to_vec_pretty(entries)?)?;
        fs::rename(&temp, &path)
    };
    write().map_err(|e| format!("Could not save history: {e}"))
}

/// Add or replace an entry. A zero id gets the next free one.
pub fn put(entry: &mut Entry) -> Result<(), String> {
    let mut all = load()?;
    if entry.id == 0 {
        entry.id = all.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    }
    match all.iter_mut().find(|e| e.id == entry.id) {
        Some(slot) => *slot = entry.clone(),
        None => all.push(entry.clone()),
    }
    save(&all)
}

pub fn remove(id: u64) -> Result<(), String> {
    let mut all = load()?;
    all.retain(|e| e.id != id);
    save(&all)
}
