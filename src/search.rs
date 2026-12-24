//! Instant file and folder search over a background name index.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::explorer;
use crate::model::lock;
use crate::winutil::drive_root;

#[derive(Clone)]
pub struct Hit {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Default)]
pub struct SearchState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub hits: Option<Vec<Hit>>,
}

pub fn run_index(state: Arc<Mutex<SearchState>>, letter: char, generation: u64) {
    lock(&state).stage = format!("Indexing files on {letter}:");
    let hits = index_drive(letter, &state, generation);
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.hits = Some(hits);
        slot.running = false;
        slot.stage.clear();
    }
}

fn index_drive(letter: char, state: &Arc<Mutex<SearchState>>, generation: u64) -> Vec<Hit> {
    let root = drive_root(letter);
    let mut hits = Vec::new();
    let mut stack = vec![root];
    let mut seen = 0u64;
    while let Some(dir) = stack.pop() {
        if lock(state).generation != generation {
            return hits;
        }
        let Ok(entries) = explorer::read_dir(&dir) else { continue };
        for (path, is_dir, size, _) in entries {
            seen += 1;
            if seen % 4000 == 0 {
                lock(state).stage = format!("Indexed {seen} items");
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if skip_dir(&name) && is_dir {
                continue;
            }
            hits.push(Hit { name, path: path.clone(), size, is_dir });
            if is_dir {
                stack.push(path);
            }
            if hits.len() >= 1_000_000 {
                return hits;
            }
        }
    }
    hits
}

fn skip_dir(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "$recycle.bin" | "system volume information")
}

pub fn query(hits: &[Hit], needle: &str) -> Vec<Hit> {
    let needle = needle.trim().to_lowercase();
    if needle.len() < 2 {
        return Vec::new();
    }
    let mut out: Vec<Hit> = hits
        .iter()
        .filter(|hit| hit.name.to_lowercase().contains(&needle))
        .cloned()
        .collect();
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    out.truncate(200);
    out
}

pub fn apply_folder_sizes(hits: &mut [Hit], sizes: &crate::explorer::Sizes) {
    for hit in hits {
        if hit.is_dir {
            if let Some(size) = sizes.get(&hit.path) {
                hit.size = *size;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_needs_two_letters_and_matches_names() {
        let hits = vec![
            Hit { name: "Notes.txt".into(), path: PathBuf::from(r"C:\Notes.txt"), size: 10, is_dir: false },
            Hit { name: "photo.png".into(), path: PathBuf::from(r"C:\photo.png"), size: 20, is_dir: false },
        ];
        assert!(query(&hits, "n").is_empty());
        let found = query(&hits, "note");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Notes.txt");
    }
}
