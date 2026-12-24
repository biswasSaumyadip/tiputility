//! Extra space recovery: Windows leftovers, old installers, empty folders, and file types.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;

use crate::model::{lock, Action, Risk, Section, Suggestion};
use crate::retarget::known_folder;
use crate::winutil::{
    can_modify, folder_size, is_cloud_only, is_link, is_reparse, on_drive, program_data,
    user_profile, windows_dir,
};

const MB: u64 = 1024 * 1024;

#[derive(Default)]
pub struct RecoverState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<Suggestion>>,
}

fn leftover(id: &str, title: &str, path: PathBuf, detail: &str, risk: Risk) -> Suggestion {
    Suggestion {
        id: id.into(),
        title: title.into(),
        path,
        detail: detail.into(),
        size: 0,
        risk,
        section: Section::Windows,
        options: vec![Action::Clean, Action::Delete],
        action: Action::Clean,
        selected: false,
        contents_only: true,
        prefix: None,
        min_age_hours: 0,
        link: false,
    }
}

pub fn windows_leftovers() -> Vec<Suggestion> {
    let win = windows_dir();
    let mut items = vec![
        leftover(
            "delivery_opt",
            "Delivery Optimization cache",
            win.join(r"SoftwareDistribution\DeliveryOptimization"),
            "Windows update sharing cache. Needs administrator rights.",
            Risk::Medium,
        ),
        leftover(
            "delivery_opt_ns",
            "Delivery Optimization cache",
            win.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache"),
            "Windows update sharing cache. Needs administrator rights.",
            Risk::Medium,
        ),
        leftover("wer_local", "Windows error reports", crate::winutil::local_appdata().join(r"Microsoft\Windows\WER"),
            "Crash reports Windows already collected.", Risk::Low),
        leftover("wer_programdata", "Windows error reports", program_data().join(r"Microsoft\Windows\WER"),
            "Crash reports Windows already collected. Needs administrator rights.", Risk::Medium),
        leftover("minidump", "Minidumps", win.join("Minidump"),
            "Small crash dumps. Needs administrator rights.", Risk::Medium),
        leftover("cbs_logs", "CBS logs", win.join(r"Logs\CBS"),
            "Windows servicing logs. Needs administrator rights.", Risk::Low),
    ];
    let memory = win.join("MEMORY.DMP");
    if memory.is_file() {
        items.push(Suggestion {
            contents_only: false,
            options: vec![Action::Delete],
            action: Action::Delete,
            size: memory.metadata().map(|m| m.len()).unwrap_or(0),
            ..leftover("memory_dmp", "Memory dump", memory, "Full crash dump. Needs administrator rights.", Risk::Medium)
        });
    }
    let old = PathBuf::from(format!(r"{}:\Windows.old", crate::winutil::drive_of(&win).unwrap_or('C')));
    if old.is_dir() {
        items.push(Suggestion {
            contents_only: false,
            options: vec![Action::Recycle, Action::Delete],
            action: Action::Recycle,
            risk: Risk::High,
            size: folder_size(&old, None),
            ..leftover("windows_old", "Windows.old", old,
                "Previous Windows install. Removing it means you cannot roll back.", Risk::High)
        });
    }
    items.push(Suggestion {
        id: "winsxs".into(),
        title: "WinSxS component cleanup".into(),
        path: win.join("WinSxS"),
        detail: "Runs DISM component cleanup. Needs administrator rights and can take a long time. Windows may not be able to uninstall some updates afterwards.".into(),
        size: 0,
        risk: Risk::High,
        section: Section::Windows,
        options: vec![Action::DismCleanup],
        action: Action::DismCleanup,
        selected: false,
        contents_only: true,
        prefix: None,
        min_age_hours: 0,
        link: false,
    });
    items.retain(|s| s.id == "winsxs" || s.path.exists());
    items
}

fn personal_roots(drive: char) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for id in ["downloads", "documents", "pictures", "videos", "desktop"] {
        if let Some(path) = known_folder(id) {
            if path.is_dir() && on_drive(&path, drive) {
                roots.push(path);
            }
        }
    }
    roots
}

pub fn old_installers(drive: char, days: u64) -> Vec<Suggestion> {
    let cutoff = SystemTime::now() - Duration::from_secs(days.max(1) * 24 * 3600);
    let Some(downloads) = known_folder("downloads") else { return Vec::new() };
    if !on_drive(&downloads, drive) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in WalkDir::new(&downloads).max_depth(3).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry.path().extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if !["exe", "msi", "iso"].contains(&ext.as_str()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if is_reparse(&meta) || is_cloud_only(&meta) || !can_modify(entry.path()) {
            continue;
        }
        let old = meta.modified().ok().is_some_and(|t| t < cutoff);
        if !old {
            continue;
        }
        let mut item = crate::scan::file_item(entry.path(), meta.len());
        item.action = Action::Recycle;
        item.selected = false;
        item.detail = format!("Installer or image in Downloads, older than {days} days.");
        out.push(item);
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out
}

pub fn empty_folders(drive: char) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for root in personal_roots(drive) {
        for entry in WalkDir::new(&root).follow_links(false).contents_first(true).into_iter().flatten() {
            if !entry.file_type().is_dir() || is_link(entry.path()) || entry.path() == root {
                continue;
            }
            if !can_modify(entry.path()) {
                continue;
            }
            let empty = fs::read_dir(entry.path()).ok().is_some_and(|mut rd| rd.next().is_none());
            if empty {
                let mut item = crate::scan::folder_item(entry.path(), 0);
                item.action = Action::Recycle;
                item.risk = Risk::Low;
                item.link = false;
                item.detail = "Empty folder.".into();
                item.selected = false;
                out.push(item);
            }
        }
    }
    out.truncate(200);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Video,
    Iso,
    Archive,
    Installer,
}

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Videos",
            Self::Iso => "Disk images",
            Self::Archive => "Archives",
            Self::Installer => "Installers",
        }
    }

    fn matches(self, ext: &str) -> bool {
        match self {
            Self::Video => ["mp4", "mkv", "avi", "mov", "wmv", "webm"].contains(&ext),
            Self::Iso => ["iso", "img"].contains(&ext),
            Self::Archive => ["zip", "7z", "rar", "tar", "gz"].contains(&ext),
            Self::Installer => ["exe", "msi"].contains(&ext),
        }
    }
}

pub fn files_of_kind(drive: char, kind: FileKind) -> Vec<Suggestion> {
    let user = user_profile();
    let root = if crate::winutil::drive_of(&user) == Some(drive) { user } else { crate::winutil::drive_root(drive) };
    let mut out = Vec::new();
    for entry in WalkDir::new(&root).follow_links(false).into_iter().filter_entry(|e| {
        let name = e.file_name().to_string_lossy().to_lowercase();
        !["windows", "program files", "program files (x86)", "programdata", "appdata", "$recycle.bin"].contains(&name.as_str())
    }).flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry.path().extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if !kind.matches(&ext) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() < MB || is_reparse(&meta) || is_cloud_only(&meta) || !can_modify(entry.path()) || !on_drive(entry.path(), drive) {
            continue;
        }
        let mut item = crate::scan::file_item(entry.path(), meta.len());
        item.action = Action::Recycle;
        item.selected = false;
        out.push(item);
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out.truncate(150);
    out
}

pub fn collect(drive: char, days: u64, kind: FileKind, excludes: &[String], state: &Arc<Mutex<RecoverState>>) -> Vec<Suggestion> {
    let set_stage = |text: &str| lock(state).stage = text.into();
    set_stage("Checking Windows leftovers");
    let mut items = windows_leftovers();
    measure_leftovers(&mut items);
    set_stage("Looking for old installers");
    items.extend(old_installers(drive, days));
    set_stage("Looking for empty folders");
    items.extend(empty_folders(drive));
    set_stage("Looking through file types");
    items.extend(files_of_kind(drive, kind));
    set_stage("Checking WSL and Docker disks");
    let wsl = crate::compact::wsl_size();
    if wsl > 0 {
        items.push(Suggestion {
            id: "wsl_compact".into(),
            title: "WSL disks".into(),
            path: crate::winutil::local_appdata().join("Packages"),
            detail: "Shuts down WSL and asks each distro to compact its disk.".into(),
            size: wsl,
            risk: Risk::Medium,
            section: Section::Windows,
            options: vec![Action::Compact],
            action: Action::Compact,
            selected: false,
            contents_only: true,
            prefix: None,
            min_age_hours: 0,
            link: false,
        });
    }
    let docker = crate::compact::docker_size();
    if docker > 0 {
        items.push(Suggestion {
            id: "docker_compact".into(),
            title: "Docker disk".into(),
            path: crate::compact::docker_vhdx().unwrap_or_else(|| crate::winutil::local_appdata().join("Docker")),
            detail: "Close Docker first. DiskWise asks WSL or Windows to compact the disk image.".into(),
            size: docker,
            risk: Risk::Medium,
            section: Section::Windows,
            options: vec![Action::Compact],
            action: Action::Compact,
            selected: false,
            contents_only: true,
            prefix: None,
            min_age_hours: 0,
            link: false,
        });
    }
    items.retain(|i| !crate::watch::excluded(&i.path, excludes));
    items.retain(|i| i.id == "winsxs" || i.id.ends_with("_compact") || i.size > 0 || i.section == Section::Folder);
    items
}

pub fn run_scan(
    state: Arc<Mutex<RecoverState>>,
    drive: char,
    days: u64,
    kind: FileKind,
    excludes: Vec<String>,
    generation: u64,
) {
    let items = collect(drive, days, kind, &excludes, &state);
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.stage.clear();
    s.result = Some(items);
}

pub fn measure_leftovers(items: &mut [Suggestion]) {
    for item in items {
        if item.id == "winsxs" {
            continue;
        }
        if item.path.is_file() {
            item.size = item.path.metadata().map(|m| m.len()).unwrap_or(0);
        } else if item.size == 0 {
            item.size = folder_size(&item.path, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_kinds_match_extensions() {
        assert!(FileKind::Video.matches("mkv"));
        assert!(FileKind::Installer.matches("msi"));
        assert!(!FileKind::Archive.matches("exe"));
    }
}
