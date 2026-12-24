use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

use crate::model::{lock, Action, Risk, Suggestion};
use crate::winutil::{can_modify, drive_root, folder_size, list_drives, local_appdata, program_data, roaming_appdata, shell_open};

#[derive(Clone, Debug, Default)]
pub struct InstalledApp {
    pub name: String,
    pub publisher: String,
    pub size: u64,
    /// Measured on disk rather than reported by the installer.
    pub measured: bool,
    pub location: Option<PathBuf>,
    pub uninstall: String,
    /// YYYY-MM-DD, or empty.
    pub installed: String,
    /// DisplayIcon or uninstall path used to load the app icon.
    pub icon: String,
}

#[derive(Default)]
pub struct AppsState {
    pub running: bool,
    pub loaded: bool,
    pub apps: Vec<InstalledApp>,
}

/// An install folder specific to one app, not a shared parent like Program Files.
fn own_folder(path: &str) -> Option<PathBuf> {
    let p = PathBuf::from(path.trim().trim_matches('"').trim_end_matches('\\'));
    let name = p.file_name()?.to_string_lossy().to_lowercase();
    let shared = ["windows", "system32", "program files", "program files (x86)", "programdata", "users", "common files"];
    (p.is_absolute() && !shared.contains(&name.as_str()) && p.is_dir()).then_some(p)
}


fn read_all() -> Vec<InstalledApp> {
    let keys = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];
    let mut out: Vec<InstalledApp> = Vec::new();
    for (hive, sub) in keys {
        let Ok(root) = RegKey::predef(hive).open_subkey(sub) else { continue };
        for key in root.enum_keys().flatten().filter_map(|k| root.open_subkey(k).ok()) {
            let text = |n: &str| key.get_value::<String, _>(n).unwrap_or_default().trim().to_string();
            let hidden = key.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1;
            let (name, uninstall) = (text("DisplayName"), text("UninstallString"));
            if hidden || name.is_empty() || uninstall.is_empty() || !text("ParentKeyName").is_empty() {
                continue;
            }
            if out.iter().any(|a| a.name == name && a.uninstall == uninstall) {
                continue;
            }
            let location = own_folder(&text("InstallLocation"));
            let icon = {
                let display = text("DisplayIcon");
                if !display.is_empty() {
                    display
                } else {
                    split_command(&uninstall).0
                }
            };
            let date = text("InstallDate");
            let installed = if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
                format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..])
            } else {
                String::new()
            };
            out.push(InstalledApp {
                size: u64::from(key.get_value::<u32, _>("EstimatedSize").unwrap_or(0)) * 1024,
                publisher: text("Publisher"),
                measured: false,
                name,
                location,
                uninstall,
                installed,
                icon,
            });
        }
    }
    out
}

/// Install folders claimed by registered apps. Does not measure folder sizes.
pub fn install_locations() -> Vec<PathBuf> {
    read_all().into_iter().filter_map(|a| a.location).collect()
}

pub fn run_load(state: Arc<Mutex<AppsState>>) {
    let apps = read_all();
    lock(&state).apps = apps.clone();
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(app) = apps.get(i) else { break };
                if let Some(dir) = &app.location {
                    let size = folder_size(dir, None);
                    if size > 0 {
                        let mut s = lock(&state);
                        s.apps[i].size = size;
                        s.apps[i].measured = true;
                    }
                }
            });
        }
    });
    let mut s = lock(&state);
    s.running = false;
    s.loaded = true;
}

/// Split an uninstall command into program and arguments.
fn split_command(command: &str) -> (String, String) {
    let c = command.trim();
    let (file, args) = if let Some(rest) = c.strip_prefix('"') {
        rest.split_once('"').unwrap_or((rest, ""))
    } else {
        // Unquoted paths may contain spaces, so end at ".exe".
        let lower = c.to_ascii_lowercase();
        let end = lower
            .match_indices(".exe")
            .map(|(i, _)| i + 4)
            .find(|&e| lower[e..].is_empty() || lower[e..].starts_with(' '));
        match end {
            Some(e) => c.split_at(e),
            None if c.contains("://") => (c, ""),
            None => c.split_once(' ').unwrap_or((c, "")),
        }
    };
    let mut args = args.trim().to_string();
    // Many MSI entries register /I (change) where /X (remove) is meant.
    if file.to_ascii_lowercase().contains("msiexec") {
        args = args.replacen("/I{", "/X{", 1).replacen("/i{", "/X{", 1);
    }
    (file.to_string(), args)
}

pub fn uninstall(app: &InstalledApp) -> Result<(), String> {
    let (file, args) = split_command(&app.uninstall);
    shell_open("open", &file, &args)
}

#[derive(Default)]
pub struct AppLeftoverState {
    pub running: bool,
    pub generation: u64,
    pub app_name: String,
    pub result: Option<Vec<Suggestion>>,
}

pub fn run_leftover_scan(state: Arc<Mutex<AppLeftoverState>>, app: InstalledApp, generation: u64) {
    let leftovers = leftovers_for(&app);
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(leftovers);
        slot.running = false;
    }
}

/// Folders that still look like they belong to this app after its uninstaller ran.
pub fn leftovers_for(app: &InstalledApp) -> Vec<Suggestion> {
    let mut found = Vec::new();
    if let Some(dir) = &app.location {
        push_leftover(&mut found, dir, "Install folder is still here after uninstall.");
    }
    let app_name = slug(&app.name);
    let folder_name = app
        .location
        .as_ref()
        .and_then(|dir| dir.file_name())
        .map(|name| slug(&name.to_string_lossy()))
        .unwrap_or_default();
    let publisher = slug(&app.publisher);
    for root in leftover_roots() {
        let Ok(entries) = fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let folder = entry.file_name().to_string_lossy().into_owned();
            if skip_shared(&folder) {
                continue;
            }
            if name_matches(&folder, &app_name, &folder_name) {
                push_leftover(&mut found, &path, "Name matches the uninstalled app.");
                continue;
            }
            if publisher.len() >= 4 && folder_matches(&folder, &publisher) {
                let Ok(children) = fs::read_dir(&path) else { continue };
                for child in children.flatten() {
                    let child_path = child.path();
                    if !child_path.is_dir() {
                        continue;
                    }
                    let child_name = child.file_name().to_string_lossy().into_owned();
                    if name_matches(&child_name, &app_name, &folder_name) {
                        push_leftover(&mut found, &child_path, "Name matches the uninstalled app.");
                    }
                }
            }
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.size));
    found
}

fn leftover_roots() -> Vec<PathBuf> {
    let mut roots = vec![local_appdata(), roaming_appdata(), program_data(), local_appdata().join("Programs")];
    for drive in list_drives() {
        let root = drive_root(drive.letter);
        roots.push(root.join("Program Files"));
        roots.push(root.join("Program Files (x86)"));
    }
    roots
}

fn skip_shared(folder: &str) -> bool {
    matches!(
        slug(folder).as_str(),
        "windows" | "microsoft" | "commonfiles" | "windowsapps" | "packages" | "temp" | "microsoftnet"
    )
}

fn name_matches(folder: &str, app_name: &str, folder_name: &str) -> bool {
    folder_matches(folder, app_name) || (!folder_name.is_empty() && folder_matches(folder, folder_name))
}

fn folder_matches(folder: &str, name: &str) -> bool {
    let folder = slug(folder);
    let name = slug(name);
    name.len() >= 4 && (folder == name || folder.starts_with(&name))
}

fn slug(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn push_leftover(out: &mut Vec<Suggestion>, path: &Path, detail: &str) {
    if out.iter().any(|item| item.path == path) || !path.is_dir() {
        return;
    }
    let size = folder_size(path, None);
    if size == 0 {
        return;
    }
    let mut item = crate::scan::folder_item(path, size);
    item.id = format!("leftover:{}", path.display());
    item.detail = detail.into();
    item.risk = Risk::Medium;
    item.selected = false;
    if can_modify(path) {
        item.options = vec![Action::Recycle, Action::Delete];
        item.action = Action::Recycle;
    } else {
        item.options.clear();
        item.detail = format!("{detail} Protected from changes here.");
    }
    out.push(item);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_uninstall_commands() {
        let t = |c: &str| split_command(c);
        assert_eq!(t(r#""C:\A B\un.exe" /S"#), (r"C:\A B\un.exe".into(), "/S".into()));
        assert_eq!(t(r"C:\A B\un.exe --x"), (r"C:\A B\un.exe".into(), "--x".into()));
        assert_eq!(t("MsiExec.exe /I{AB-1}"), ("MsiExec.exe".into(), "/X{AB-1}".into()));
        assert_eq!(t("steam://uninstall/42"), ("steam://uninstall/42".into(), "".into()));
        assert_eq!(t(r#""C:\Steam\steam.exe" steam://uninstall/42"#).1, "steam://uninstall/42");
    }

    #[test]
    fn leftover_names_need_a_real_match() {
        assert!(folder_matches("BraveSoftware", "Brave"));
        assert!(folder_matches("Notepad++", "Notepad++"));
        assert!(!folder_matches("Microsoft", "Word"));
        assert!(!folder_matches("App", "Application"));
        assert!(!name_matches("Microsoft", "word", ""));
    }

    #[test]
    fn leftover_scan_finds_a_remaining_install_folder() {
        let dir = std::env::temp_dir().join("diskwise-leftover-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keep.txt"), b"leftover").unwrap();
        let app = InstalledApp {
            name: "DiskWiseLeftoverTestApp".into(),
            location: Some(dir.clone()),
            ..Default::default()
        };
        let found = leftovers_for(&app);
        assert!(found.iter().any(|item| item.path == dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
