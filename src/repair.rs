//! Finish or roll back a move that stopped with a .diskwise-old folder.

use std::fs;
use std::path::{Path, PathBuf};

use crate::brand::{ASIDE_SUFFIX, LEGACY_ASIDE_SUFFIX};
use crate::history::{self, Status};
use crate::winutil::{can_modify, remove_tree};

#[derive(Clone, Debug)]
pub struct Interrupted {
    pub title: String,
    pub from: PathBuf,
    pub aside: PathBuf,
    pub to: Option<PathBuf>,
    pub history_id: u64,
}

fn aside_for(from: &Path) -> Option<PathBuf> {
    let mut name = from.file_name()?.to_os_string();
    name.push(ASIDE_SUFFIX);
    let current = from.with_file_name(&name);
    if current.exists() {
        return Some(current);
    }
    let mut legacy = from.file_name()?.to_os_string();
    legacy.push(LEGACY_ASIDE_SUFFIX);
    let old = from.with_file_name(legacy);
    old.exists().then_some(old)
}

pub fn list() -> Vec<Interrupted> {
    let Ok(entries) = history::load() else { return Vec::new() };
    entries
        .into_iter()
        .filter(|e| e.status == Status::InProgress)
        .filter_map(|e| {
            let aside = aside_for(&e.from)?;
            Some(Interrupted {
                title: e.title,
                from: e.from,
                aside,
                to: e.to,
                history_id: e.id,
            })
        })
        .collect()
}

pub fn restore(item: &Interrupted) -> Result<(), String> {
    if !can_modify(&item.from) && item.from.exists() {
        return Err("This location is protected.".into());
    }
    if item.from.exists() && !item.from.is_symlink() {
        return Err(format!("{} already exists. Rename or remove it first.", item.from.display()));
    }
    if item.from.is_symlink() {
        fs::remove_dir(&item.from).or_else(|_| fs::remove_file(&item.from)).map_err(|e| e.to_string())?;
    }
    fs::rename(&item.aside, &item.from).map_err(|e| e.to_string())?;
    if let Some(to) = &item.to {
        if to.exists() {
            let _ = remove_tree(to, None, false);
        }
    }
    let _ = history::remove(item.history_id);
    Ok(())
}

pub fn finish(item: &Interrupted) -> Result<(), String> {
    let Some(to) = &item.to else {
        return Err("The destination is unknown.".into());
    };
    if !to.exists() {
        return Err(format!("{} is missing, so the leftover copy was kept.", to.display()));
    }
    let removed = remove_tree(&item.aside, None, false);
    if removed.failed > 0 {
        return Err("Some leftover files are still in use.".into());
    }
    if let Ok(mut all) = history::load() {
        if let Some(entry) = all.iter_mut().find(|e| e.id == item.history_id) {
            entry.status = Status::Done;
            let _ = history::put(entry);
        }
    }
    Ok(())
}
