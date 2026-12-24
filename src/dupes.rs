//! Find duplicate personal files by size, then by content hash.

use std::collections::HashMap;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use walkdir::WalkDir;

use crate::model::lock;
use crate::retarget::known_folder;
use crate::winutil::{can_modify, is_cloud_only, is_link, is_reparse, on_drive, user_profile};

const MIN_DUP: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct DupeFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
    pub keep: bool,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub struct DupeGroup {
    pub size: u64,
    pub files: Vec<DupeFile>,
}

#[derive(Default)]
pub struct DupeState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub groups: Option<Vec<DupeGroup>>,
}

fn skip_dir(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    ["windows", "program files", "program files (x86)", "programdata", "appdata", "$recycle.bin", "system volume information"]
        .contains(&name.as_str())
}

fn hash_file(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        buf[..n].hash(&mut hasher);
    }
    Some(hasher.finish())
}

fn default_roots(drive: char) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for id in ["downloads", "videos", "documents", "pictures", "desktop"] {
        if let Some(path) = known_folder(id).or_else(|| match id {
            "documents" => Some(user_profile().join("Documents")),
            "pictures" => Some(user_profile().join("Pictures")),
            "desktop" => Some(user_profile().join("Desktop")),
            _ => None,
        }) {
            if path.is_dir() && on_drive(&path, drive) && can_modify(&path) {
                roots.push(path);
            }
        }
    }
    roots
}

pub fn scan(drive: char, extra: Option<PathBuf>) -> Vec<DupeGroup> {
    let mut roots = default_roots(drive);
    if let Some(extra) = extra {
        if extra.is_dir() && on_drive(&extra, drive) && can_modify(&extra) && !roots.iter().any(|r| extra.starts_with(r)) {
            roots.push(extra);
        }
    }
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for root in roots {
        for entry in WalkDir::new(&root).follow_links(false).into_iter().filter_entry(|e| !skip_dir(e.path())).flatten() {
            if !entry.file_type().is_file() || is_link(entry.path()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() < MIN_DUP || is_reparse(&meta) || is_cloud_only(&meta) || !can_modify(entry.path()) {
                continue;
            }
            by_size.entry(meta.len()).or_default().push(entry.path().to_path_buf());
        }
    }
    let mut groups = Vec::new();
    for (size, paths) in by_size {
        if paths.len() < 2 {
            continue;
        }
        let mut by_hash: HashMap<u64, Vec<DupeFile>> = HashMap::new();
        for path in paths {
            let Some(hash) = hash_file(&path) else { continue };
            let modified = path.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            by_hash.entry(hash).or_default().push(DupeFile {
                path,
                size,
                modified,
                keep: false,
                selected: false,
            });
        }
        for mut files in by_hash.into_values() {
            if files.len() < 2 {
                continue;
            }
            files.sort_by_key(|f| std::cmp::Reverse(f.modified));
            files[0].keep = true;
            groups.push(DupeGroup { size, files });
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.size * (g.files.len() as u64 - 1)));
    groups
}

pub fn run_scan(state: Arc<Mutex<DupeState>>, drive: char, extra: Option<PathBuf>, generation: u64) {
    lock(&state).stage = "Looking for duplicate files".into();
    let groups = scan(drive, extra);
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.groups = Some(groups);
}

pub fn extras(groups: &[DupeGroup]) -> Vec<crate::model::Suggestion> {
    let mut out = Vec::new();
    for group in groups {
        for file in &group.files {
            if file.selected && !file.keep {
                let mut item = crate::scan::file_item(&file.path, file.size);
                item.action = crate::model::Action::Recycle;
                item.selected = true;
                item.detail = "Duplicate copy. The kept file stays.".into();
                out.push(item);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_duplicate_temp_files() {
        let dir = std::env::temp_dir().join("spaceshift-dupes-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let payload = vec![7u8; (MIN_DUP + 16) as usize];
        fs::write(dir.join("a.bin"), &payload).unwrap();
        fs::write(dir.join("b.bin"), &payload).unwrap();
        fs::write(dir.join("c.bin"), vec![1u8; (MIN_DUP + 16) as usize]).unwrap();
        // temp_dir may be under Local\Temp, which can_modify allows.
        if can_modify(&dir) {
            let groups = scan(crate::winutil::drive_of(&dir).unwrap_or('C'), Some(dir.clone()));
            assert!(groups.iter().any(|g| g.files.len() == 2));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
