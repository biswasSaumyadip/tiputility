//! Privacy leftovers: browser site data, recent files, clipboard, and activity history.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::browser;
use crate::model::{lock, Action, Risk, Section, Suggestion};
use crate::winutil::{folder_size, local_appdata, roaming_appdata};

#[derive(Default)]
pub struct PrivacyState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<Suggestion>>,
}

fn item(id: &str, title: &str, path: PathBuf, detail: &str, contents_only: bool) -> Suggestion {
    let size = if path.is_file() {
        path.metadata().map(|m| m.len()).unwrap_or(0)
    } else {
        folder_size(&path, None)
    };
    Suggestion {
        id: id.into(),
        title: title.into(),
        path,
        detail: detail.into(),
        size,
        risk: Risk::Medium,
        section: Section::Browser,
        options: vec![Action::Clean, Action::Delete],
        action: Action::Clean,
        selected: false,
        contents_only,
        prefix: None,
        min_age_hours: 0,
        link: false,
    }
}

fn set_stage(state: &Arc<Mutex<PrivacyState>>, text: &str) {
    lock(state).stage = text.into();
}

pub fn browser_privacy() -> Vec<Suggestion> {
    browser::suggestions()
        .into_iter()
        .filter(|s| browser::is_privacy_id(&s.id))
        .map(|mut s| {
            s.selected = false;
            s
        })
        .collect()
}

fn activity_caches() -> Vec<Suggestion> {
    let root = local_appdata().join("ConnectedDevicesPlatform");
    let mut out = Vec::new();
    for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let db = dir.join("ActivitiesCache.db");
        if !db.is_file() {
            continue;
        }
        let mut size = db.metadata().map(|m| m.len()).unwrap_or(0);
        for extra in ["ActivitiesCache.db-shm", "ActivitiesCache.db-wal"] {
            size += dir.join(extra).metadata().map(|m| m.len()).unwrap_or(0);
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        out.push(Suggestion {
            size,
            contents_only: false,
            options: vec![Action::Delete],
            action: Action::Delete,
            ..item(
                &format!("activity:{name}"),
                &format!("Activity history ({name})"),
                db,
                "Clears the local Windows activity timeline for this account. Close apps that use Phone Link first.",
                false,
            )
        });
    }
    out
}

pub fn traces() -> Vec<Suggestion> {
    let recent = roaming_appdata().join(r"Microsoft\Windows\Recent");
    let clipboard = local_appdata().join(r"Microsoft\Windows\Clipboard");
    let history = local_appdata().join(r"Microsoft\Windows\History\History.IE5");
    let mut out = vec![
        item(
            "recent_files",
            "Recent files and jump lists",
            recent,
            "Shortcuts Windows keeps for recently opened files. The files themselves stay.",
            true,
        ),
        item(
            "clipboard_history",
            "Clipboard history",
            clipboard,
            "Pinned and saved clipboard items. The current clipboard is cleared separately.",
            true,
        ),
        Suggestion {
            id: "clipboard_now".into(),
            title: "Current clipboard".into(),
            path: local_appdata().join(r"Microsoft\Windows\Clipboard"),
            detail: "Empties what is on the clipboard right now.".into(),
            size: 0,
            risk: Risk::Low,
            section: Section::Browser,
            options: vec![Action::ClearClipboard],
            action: Action::ClearClipboard,
            selected: false,
            contents_only: true,
            prefix: None,
            min_age_hours: 0,
            link: false,
        },
        item(
            "ie_history",
            "Windows legacy history",
            history,
            "Old Windows and Internet Explorer history folders.",
            true,
        ),
    ];
    out.extend(activity_caches());
    out.retain(|s| s.id == "clipboard_now" || s.path.exists());
    out
}

pub fn collect_browser(state: &Arc<Mutex<PrivacyState>>) -> Vec<Suggestion> {
    set_stage(state, "Reading browser privacy leftovers");
    browser_privacy()
}

pub fn collect_traces(state: &Arc<Mutex<PrivacyState>>) -> Vec<Suggestion> {
    set_stage(state, "Reading recent files, clipboard, and activity history");
    traces()
}

pub fn run_scan(state: Arc<Mutex<PrivacyState>>, traces: bool, generation: u64) {
    let items = if traces { collect_traces(&state) } else { collect_browser(&state) };
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.stage.clear();
    s.result = Some(items);
}

pub fn is_activity_cache(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    if !name.starts_with("activitiescache.db") {
        return false;
    }
    let Some(parent) = path.parent() else { return false };
    let root = local_appdata().join("ConnectedDevicesPlatform");
    parent.parent() == Some(root.as_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_cache_path_is_narrow() {
        let root = local_appdata().join("ConnectedDevicesPlatform");
        assert!(is_activity_cache(&root.join("abc").join("ActivitiesCache.db")));
        assert!(!is_activity_cache(&root.join("Connected Devices Platform certificates.sst")));
        assert!(!is_activity_cache(&root.join("ActivitiesCache.db")));
    }
}
