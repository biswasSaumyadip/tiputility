use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use winreg::enums::{RegType, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ};
use winreg::{RegKey, RegValue};

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action, Risk, Suggestion};
use crate::retarget::Change;
use crate::winutil::now_string;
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
    /// True when this listing lives under HKLM.
    pub hive_machine: bool,
    /// True when this listing lives under WOW6432Node.
    pub wow64: bool,
    /// Uninstall subkey name.
    pub key_name: String,
    /// InstallLocation even when the folder is gone.
    pub listed_location: Option<PathBuf>,
    /// Why this listing looks broken, if it does.
    pub broken: Option<String>,
    /// Drive letter of the install folder, if one is listed.
    pub drive: Option<char>,
    /// True when the listed install folder is present.
    pub folder_present: bool,
}

#[derive(Default)]
pub struct AppsState {
    pub running: bool,
    pub loaded: bool,
    pub generation: u64,
    pub apps: Vec<InstalledApp>,
}

fn uninstall_roots() -> [(winreg::HKEY, &'static str, bool, bool); 3] {
    [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", true, false),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", true, true),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", false, false),
    ]
}

fn read_all() -> Vec<InstalledApp> {
    let mut out: Vec<InstalledApp> = Vec::new();
    for (hive, sub, hive_machine, wow64) in uninstall_roots() {
        let Ok(root) = RegKey::predef(hive).open_subkey(sub) else { continue };
        for key_name in root.enum_keys().flatten() {
            let Ok(key) = root.open_subkey(&key_name) else { continue };
            let text = |n: &str| key.get_value::<String, _>(n).unwrap_or_default().trim().to_string();
            let hidden = key.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1;
            let (name, uninstall) = (text("DisplayName"), text("UninstallString"));
            if hidden || name.is_empty() || !text("ParentKeyName").is_empty() {
                continue;
            }
            let listed_location = listed_folder(&text("InstallLocation"));
            if uninstall.is_empty() && listed_location.as_ref().is_none_or(|p| p.exists()) {
                continue;
            }
            if out.iter().any(|a| a.name == name && a.uninstall == uninstall) {
                continue;
            }
            let location = listed_location.as_ref().filter(|p| p.is_dir()).cloned();
            let folder_present = location.is_some();
            let drive = listed_location.as_ref().and_then(|p| crate::winutil::drive_of(p));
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
            let mut app = InstalledApp {
                size: u64::from(key.get_value::<u32, _>("EstimatedSize").unwrap_or(0)) * 1024,
                publisher: text("Publisher"),
                measured: false,
                name,
                location,
                uninstall,
                installed,
                icon,
                hive_machine,
                wow64,
                key_name,
                listed_location,
                broken: None,
                drive,
                folder_present,
            };
            app.broken = broken_reason(&app);
            out.push(app);
        }
    }
    out
}

fn listed_folder(path: &str) -> Option<PathBuf> {
    let p = PathBuf::from(path.trim().trim_matches('"').trim_end_matches('\\'));
    let name = p.file_name()?.to_string_lossy().to_lowercase();
    let shared = ["windows", "system32", "program files", "program files (x86)", "programdata", "users", "common files"];
    (p.is_absolute() && !shared.contains(&name.as_str())).then_some(p)
}

pub fn broken_reason(app: &InstalledApp) -> Option<String> {
    let folder_gone = app.listed_location.as_ref().is_some_and(|p| !p.exists());
    if folder_gone {
        return Some("The install folder is missing.".into());
    }
    if app.location.is_some() {
        return None;
    }
    if app.uninstall.trim().is_empty() {
        return Some("No uninstaller is registered.".into());
    }
    if uninstaller_missing(&app.uninstall) && !package_cache_uninstaller(&app.uninstall) {
        return Some("The uninstaller is missing.".into());
    }
    None
}

fn package_cache_uninstaller(command: &str) -> bool {
    split_command(command).0.to_ascii_lowercase().contains(r"\package cache\")
}

fn uninstaller_missing(command: &str) -> bool {
    let (file, _) = split_command(command);
    let lower = file.to_ascii_lowercase();
    if lower.contains("msiexec") || lower.contains("://") || lower.ends_with("rundll32.exe") {
        return false;
    }
    let path = PathBuf::from(file.trim_matches('"'));
    path.is_absolute() && !path.exists()
}

/// Install folders claimed by registered apps. Does not measure folder sizes.
pub fn install_locations() -> Vec<PathBuf> {
    read_all().into_iter().filter_map(|a| a.location).collect()
}

pub fn run_load(state: Arc<Mutex<AppsState>>) {
    let apps = read_all();
    {
        let mut s = lock(&state);
        s.apps = apps.clone();
        s.generation = s.generation.wrapping_add(1);
    }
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
                        if let Some(listed) = s.apps.iter_mut().find(|listed| {
                            listed.key_name == app.key_name && listed.hive_machine == app.hive_machine && listed.wow64 == app.wow64
                        }) {
                            listed.size = size;
                            listed.measured = true;
                            s.generation = s.generation.wrapping_add(1);
                        }
                    }
                }
            });
        }
    });
    let mut s = lock(&state);
    s.running = false;
    s.loaded = true;
    s.generation = s.generation.wrapping_add(1);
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
    if app.uninstall.trim().is_empty() {
        return Err("This listing has no uninstaller.".into());
    }
    let (file, args) = split_command(&app.uninstall);
    shell_open("open", &file, &args)
}

#[derive(Serialize, Deserialize)]
struct ListingBackup {
    machine: bool,
    wow64: bool,
    key_name: String,
    values: Vec<SavedValue>,
}

#[derive(Serialize, Deserialize)]
struct SavedValue {
    name: String,
    vtype: u32,
    bytes: Vec<u8>,
}

fn uninstall_parent(machine: bool, wow64: bool, access: u32) -> Result<RegKey, String> {
    let hive = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let path = if wow64 {
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"
    } else {
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"
    };
    RegKey::predef(hive).open_subkey_with_flags(path, access).map_err(|e| {
        if machine {
            format!("Changing a system uninstall listing needs administrator rights: {e}")
        } else {
            e.to_string()
        }
    })
}

fn type_code(vtype: RegType) -> u32 {
    match vtype {
        REG_SZ => 1,
        REG_EXPAND_SZ => 2,
        REG_BINARY => 3,
        REG_DWORD => 4,
        REG_MULTI_SZ => 7,
        REG_QWORD => 11,
        _ => 3,
    }
}

fn type_from(code: u32) -> RegType {
    match code {
        1 => REG_SZ,
        2 => REG_EXPAND_SZ,
        4 => REG_DWORD,
        7 => REG_MULTI_SZ,
        11 => REG_QWORD,
        _ => REG_BINARY,
    }
}

/// Remove one broken Uninstall listing after writing a backup History can restore.
pub fn remove_listing(app: &InstalledApp) -> Result<(), String> {
    if app.broken.is_none() {
        return Err("Only a broken uninstall listing can be removed here.".into());
    }
    if app.key_name.is_empty() {
        return Err("This listing has no registry key.".into());
    }
    let parent = uninstall_parent(app.hive_machine, app.wow64, KEY_READ | KEY_WRITE)?;
    let key = parent.open_subkey_with_flags(&app.key_name, KEY_READ).map_err(|e| e.to_string())?;
    let mut values = Vec::new();
    for item in key.enum_values().flatten() {
        let raw = key.get_raw_value(&item.0).map_err(|e| e.to_string())?;
        values.push(SavedValue { name: item.0, vtype: type_code(raw.vtype), bytes: raw.bytes });
    }
    let backup = ListingBackup {
        machine: app.hive_machine,
        wow64: app.wow64,
        key_name: app.key_name.clone(),
        values,
    };
    let text = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    let dir = crate::brand::data_dir().join("uninstall-backups");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = app.key_name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    fs::write(dir.join(format!("{safe}.json")), &text).map_err(|e| e.to_string())?;
    parent.delete_subkey_all(&app.key_name).map_err(|e| e.to_string())?;
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: app.name.clone(),
        action: Action::RemoveListing,
        from: PathBuf::from(&app.key_name),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::UninstallKey { backup: text }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

pub fn restore_listing(text: &str) -> Result<(), String> {
    let backup: ListingBackup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let parent = uninstall_parent(backup.machine, backup.wow64, KEY_WRITE)?;
    let (key, _) = parent.create_subkey(&backup.key_name).map_err(|e| e.to_string())?;
    for value in backup.values {
        key.set_raw_value(&value.name, &RegValue { bytes: value.bytes, vtype: type_from(value.vtype) })
            .map_err(|e| e.to_string())?;
    }
    Ok(())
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
        assert!(uninstaller_missing(r"C:\Definitely Missing\unins000.exe"));
        assert!(!uninstaller_missing("MsiExec.exe /X{AB-1}"));
        assert!(!uninstaller_missing("steam://uninstall/42"));
        let installed = InstalledApp {
            name: "Still Here".into(),
            uninstall: r"C:\Definitely Missing\unins000.exe".into(),
            location: Some(std::env::temp_dir()),
            listed_location: Some(std::env::temp_dir()),
            ..Default::default()
        };
        assert!(broken_reason(&installed).is_none());
        let gone = InstalledApp {
            name: "Gone".into(),
            uninstall: r"C:\Definitely Missing\unins000.exe".into(),
            listed_location: Some(PathBuf::from(r"C:\Definitely Missing\GoneApp")),
            ..Default::default()
        };
        assert_eq!(broken_reason(&gone).as_deref(), Some("The install folder is missing."));
    }

    #[test]
    fn broken_listing_can_be_removed_and_restored() {
        let key_name = "DiskWiseBrokenTest";
        let parent = uninstall_parent(false, false, KEY_READ | KEY_WRITE).unwrap();
        let _ = parent.delete_subkey_all(key_name);
        let (key, _) = parent.create_subkey(key_name).unwrap();
        key.set_value("DisplayName", &"DiskWise Broken Test").unwrap();
        key.set_value("UninstallString", &r"C:\Definitely Missing\unins000.exe").unwrap();
        let app = read_all()
            .into_iter()
            .find(|a| a.key_name == key_name)
            .expect("test listing");
        assert_eq!(app.broken.as_deref(), Some("The uninstaller is missing."));
        remove_listing(&app).unwrap();
        assert!(read_all().into_iter().all(|a| a.key_name != key_name));
        let backup = fs::read_to_string(crate::brand::data_dir().join("uninstall-backups").join("DiskWiseBrokenTest.json")).unwrap();
        restore_listing(&backup).unwrap();
        assert!(read_all().into_iter().any(|a| a.key_name == key_name));
        let _ = parent.delete_subkey_all(key_name);
        if let Ok(entries) = history::load() {
            for entry in entries.into_iter().filter(|e| e.title == "DiskWise Broken Test") {
                let _ = history::remove(entry.id);
            }
        }
        let _ = fs::remove_file(crate::brand::data_dir().join("uninstall-backups").join("DiskWiseBrokenTest.json"));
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
