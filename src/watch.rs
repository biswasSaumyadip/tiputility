//! Growth watch, uninstall leftovers, and the exclude list.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::apps;
use crate::model::{lock, Suggestion};
use crate::winutil::{can_modify, folder_size, local_appdata, program_data};

#[derive(Default)]
pub struct LeftoverState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub leftovers: Option<Vec<Suggestion>>,
    pub interrupted: Option<Vec<crate::repair::Interrupted>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Snapshot {
    pub sizes: HashMap<String, u64>,
}

fn snap_file() -> PathBuf {
    crate::brand::data_dir().join("sizes.json")
}

pub fn load_snapshot() -> Snapshot {
    fs::read_to_string(snap_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_snapshot(items: &[Suggestion]) {
    let mut sizes = HashMap::new();
    for item in items {
        sizes.insert(item.path.to_string_lossy().to_lowercase(), item.size);
    }
    let _ = fs::create_dir_all(crate::brand::data_dir());
    let _ = fs::write(snap_file(), serde_json::to_vec_pretty(&Snapshot { sizes }).unwrap_or_default());
}

#[derive(Clone, Debug)]
pub struct Growth {
    pub title: String,
    pub path: PathBuf,
    pub before: u64,
    pub after: u64,
}

fn drive_snap_file(letter: char) -> PathBuf {
    crate::brand::data_dir().join(format!("drive-{}.json", letter.to_ascii_uppercase()))
}

pub fn load_drive_snapshot(letter: char) -> Snapshot {
    fs::read_to_string(drive_snap_file(letter)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_drive_snapshot(letter: char, sizes: &crate::explorer::Sizes) {
    let mut stored = HashMap::new();
    for (path, size) in sizes {
        if *size >= 8 * 1024 * 1024 {
            stored.insert(path.to_string_lossy().to_lowercase(), *size);
        }
    }
    let _ = fs::create_dir_all(crate::brand::data_dir());
    let _ = fs::write(drive_snap_file(letter), serde_json::to_vec_pretty(&Snapshot { sizes: stored }).unwrap_or_default());
}

pub fn drive_growth(sizes: &crate::explorer::Sizes, previous: &Snapshot) -> Vec<Growth> {
    let mut out = Vec::new();
    if previous.sizes.is_empty() {
        return out;
    }
    for (path, size) in sizes {
        if *size < 8 * 1024 * 1024 {
            continue;
        }
        let key = path.to_string_lossy().to_lowercase();
        if let Some(&before) = previous.sizes.get(&key) {
            if *size > before + 8 * 1024 * 1024 {
                out.push(Growth {
                    title: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    path: path.clone(),
                    before,
                    after: *size,
                });
            }
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.after.saturating_sub(g.before)));
    out.truncate(40);
    out
}

pub fn growth(items: &[Suggestion], previous: &Snapshot) -> Vec<Growth> {
    let mut out = Vec::new();
    for item in items {
        let key = item.path.to_string_lossy().to_lowercase();
        if let Some(&before) = previous.sizes.get(&key) {
            if item.size > before + 8 * 1024 * 1024 {
                out.push(Growth {
                    title: item.title.clone(),
                    path: item.path.clone(),
                    before,
                    after: item.size,
                });
            }
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.after.saturating_sub(g.before)));
    out
}

pub fn excluded(path: &Path, excludes: &[String]) -> bool {
    let p = path.to_string_lossy().replace('/', "\\").to_lowercase();
    excludes.iter().any(|e| {
        let e = e.trim().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        !e.is_empty() && (p == e || p.starts_with(&format!(r"{e}\")))
    })
}

fn set_stage(state: Option<&Arc<Mutex<LeftoverState>>>, text: impl Into<String>) {
    if let Some(state) = state {
        lock(state).stage = text.into();
    }
}

fn collect_leftovers(state: Option<&Arc<Mutex<LeftoverState>>>) -> Vec<Suggestion> {
    set_stage(state, "Reading installed apps");
    let installed = apps::install_locations();
    let mut roots = vec![local_appdata().join("Programs"), program_data()];
    for drive in crate::winutil::list_drives() {
        let root = crate::winutil::drive_root(drive.letter);
        roots.push(root.join("Program Files"));
        roots.push(root.join("Program Files (x86)"));
    }
    let mut out = Vec::new();
    for root in roots {
        set_stage(state, format!("Checking {}", root.display()));
        for entry in fs::read_dir(&root).into_iter().flatten().flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if ["windows", "microsoft", "common files", "windowsapps", "modifiablewindowsapps"].contains(&name.as_str()) {
                continue;
            }
            let known = installed.iter().any(|loc| path == *loc || loc.starts_with(&path) || path.starts_with(loc));
            if known {
                continue;
            }
            let size = folder_size(&path, None);
            if size < 20 * 1024 * 1024 {
                continue;
            }
            if !can_modify(&path) && !path.starts_with(local_appdata().join("Programs")) {
                // Program Files is protected from DiskWise deletes. Still show it.
            }
            let mut item = crate::scan::folder_item(&path, size);
            item.detail = "No installed app claims this folder. Check before removing it.".into();
            item.selected = false;
            if !can_modify(&path) {
                item.options.clear();
            } else {
                item.action = crate::model::Action::Recycle;
            }
            out.push(item);
        }
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out.truncate(80);
    out
}

pub fn run_leftovers(state: Arc<Mutex<LeftoverState>>, generation: u64) {
    let leftovers = collect_leftovers(Some(&state));
    set_stage(Some(&state), "Checking interrupted moves");
    let interrupted = crate::repair::list();
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.stage.clear();
    s.leftovers = Some(leftovers);
    s.interrupted = Some(interrupted);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn exclude_matches_folder_and_children() {
        let excludes = vec![r"C:\Users\me\Videos".into()];
        assert!(excluded(Path::new(r"C:\Users\me\Videos"), &excludes));
        assert!(excluded(Path::new(r"C:\Users\me\Videos\clip.mp4"), &excludes));
        assert!(!excluded(Path::new(r"C:\Users\me\Video"), &excludes));
    }

    #[test]
    fn drive_growth_reports_folders_that_grew() {
        let mut sizes = crate::explorer::Sizes::new();
        sizes.insert(PathBuf::from(r"C:\Users\me\Videos"), 40 * 1024 * 1024);
        let mut previous = Snapshot::default();
        previous.sizes.insert(r"c:\users\me\videos".into(), 20 * 1024 * 1024);
        let grew = drive_growth(&sizes, &previous);
        assert_eq!(grew.len(), 1);
        assert_eq!(grew[0].before, 20 * 1024 * 1024);
        assert_eq!(grew[0].after, 40 * 1024 * 1024);
    }
}
