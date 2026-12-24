//! List startup items and disable them with a backup that History can restore.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use winreg::enums::{
    RegType, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_EXPAND_SZ, REG_SZ,
};
use winreg::types::FromRegValue;
use winreg::{RegKey, RegValue};

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action, Risk};
use crate::retarget::Change;
use crate::winutil::{now_string, user_profile};

#[derive(Default)]
pub struct StartupState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<StartupItem>>,
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const EXPLORER_HANDLERS: &[(&str, &str)] = &[
    (r"Software\Classes\*\shellex\ContextMenuHandlers", "Explorer · files"),
    (r"Software\Classes\Directory\shellex\ContextMenuHandlers", "Explorer · folders"),
    (r"Software\Classes\Directory\Background\shellex\ContextMenuHandlers", "Explorer · folder background"),
    (r"Software\Classes\Folder\shellex\ContextMenuHandlers", "Explorer · Folder"),
    (r"Software\Classes\Drive\shellex\ContextMenuHandlers", "Explorer · drives"),
    (r"Software\Classes\AllFilesystemObjects\shellex\ContextMenuHandlers", "Explorer · files and folders"),
    (r"Software\Classes\*\shellex\PropertySheetHandlers", "Explorer · file properties"),
    (r"Software\Classes\Directory\shellex\DragDropHandlers", "Explorer · folder drag and drop"),
    (r"Software\Classes\Folder\shellex\DragDropHandlers", "Explorer · Folder drag and drop"),
    (r"Software\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers", "Explorer · icon overlay"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupGroup {
    Logon,
    Task,
    Explorer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupGroupFilter {
    All,
    Logon,
    Task,
    Explorer,
}

impl StartupGroupFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Logon => "Logon",
            Self::Task => "Tasks",
            Self::Explorer => "Explorer",
        }
    }

    pub fn keeps(self, group: StartupGroup) -> bool {
        match self {
            Self::All => true,
            Self::Logon => group == StartupGroup::Logon,
            Self::Task => group == StartupGroup::Task,
            Self::Explorer => group == StartupGroup::Explorer,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum StartupKind {
    Run { machine: bool, once: bool, name: String },
    Folder { path: PathBuf },
    Task { name: String },
    PolicyRun { machine: bool, name: String },
    Explorer { machine: bool, wow64: bool, path: String, key: String },
    Winlogon { name: String },
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub location: String,
    pub enabled: bool,
    pub exists: bool,
    pub locked: bool,
    pub risk: Risk,
    pub group: StartupGroup,
    pub kind: StartupKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedValue {
    name: String,
    vtype: u32,
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    kind: StartupKind,
    command: String,
    raw: Option<Vec<u8>>,
    expandable: bool,
    moved_to: Option<PathBuf>,
    #[serde(default)]
    values: Vec<SavedValue>,
}

fn hive(machine: bool) -> RegKey {
    RegKey::predef(if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER })
}

fn run_key(machine: bool, once: bool, access: u32) -> std::io::Result<RegKey> {
    let path = if once {
        r"Software\Microsoft\Windows\CurrentVersion\RunOnce"
    } else {
        r"Software\Microsoft\Windows\CurrentVersion\Run"
    };
    hive(machine).open_subkey_with_flags(path, access)
}

fn policy_run_key(machine: bool, access: u32) -> std::io::Result<RegKey> {
    hive(machine).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer\Run", access)
}

fn looks_microsoft(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("microsoft") || t.contains(r"\windows\") || t.contains("windows defender")
}

fn target_exists(command: &str) -> bool {
    let trimmed = command.trim().trim_matches('"');
    let path = trimmed.split("\" ").next().unwrap_or(trimmed);
    let path = path.split(" /").next().unwrap_or(path).trim_matches('"');
    Path::new(path).exists() || Path::new(trimmed).exists()
}

fn disabled_dir() -> PathBuf {
    crate::brand::data_dir().join("startup-disabled")
}

fn type_code(vtype: RegType) -> u32 {
    match vtype {
        REG_SZ => 1,
        REG_EXPAND_SZ => 2,
        winreg::enums::REG_BINARY => 3,
        winreg::enums::REG_DWORD => 4,
        winreg::enums::REG_MULTI_SZ => 7,
        winreg::enums::REG_QWORD => 11,
        _ => 3,
    }
}

fn type_from(code: u32) -> RegType {
    match code {
        1 => REG_SZ,
        2 => REG_EXPAND_SZ,
        4 => winreg::enums::REG_DWORD,
        7 => winreg::enums::REG_MULTI_SZ,
        11 => winreg::enums::REG_QWORD,
        _ => winreg::enums::REG_BINARY,
    }
}

fn list_run(machine: bool, once: bool) -> Vec<StartupItem> {
    let Ok(key) = run_key(machine, once, KEY_READ) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, value) in key.enum_values().flatten() {
        let command = String::from_reg_value(&value).unwrap_or_default();
        let location = format!(
            "{} {}",
            if machine { "HKLM" } else { "HKCU" },
            if once { "RunOnce" } else { "Run" }
        );
        let risk = if machine || looks_microsoft(&format!("{name} {command}")) { Risk::High } else { Risk::Medium };
        out.push(StartupItem {
            id: format!("run:{}:{}:{name}", machine as u8, once as u8),
            name: name.clone(),
            exists: target_exists(&command),
            command,
            location,
            enabled: true,
            locked: false,
            risk,
            group: StartupGroup::Logon,
            kind: StartupKind::Run { machine, once, name },
        });
    }
    out
}

fn list_policy_run(machine: bool) -> Vec<StartupItem> {
    let Ok(key) = policy_run_key(machine, KEY_READ) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, value) in key.enum_values().flatten() {
        let command = String::from_reg_value(&value).unwrap_or_default();
        out.push(StartupItem {
            id: format!("policy:{}:{name}", machine as u8),
            exists: target_exists(&command),
            risk: Risk::High,
            command,
            location: format!("{} Policy Run", if machine { "HKLM" } else { "HKCU" }),
            enabled: true,
            locked: false,
            group: StartupGroup::Logon,
            name: name.clone(),
            kind: StartupKind::PolicyRun { machine, name },
        });
    }
    out
}

fn list_winlogon() -> Vec<StartupItem> {
    let Ok(key) = hive(true).open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon", KEY_READ) else {
        return Vec::new();
    };
    ["Shell", "Userinit"]
        .into_iter()
        .filter_map(|name| {
            let command: String = key.get_value(name).ok()?;
            Some(StartupItem {
                id: format!("winlogon:{name}"),
                exists: target_exists(command.split(',').next().unwrap_or(&command)),
                risk: Risk::High,
                command,
                location: "Winlogon".into(),
                enabled: true,
                locked: true,
                group: StartupGroup::Logon,
                name: name.into(),
                kind: StartupKind::Winlogon { name: name.into() },
            })
        })
        .collect()
}

fn list_folder(dir: PathBuf, location: &str) -> Vec<StartupItem> {
    fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let command = path.display().to_string();
            StartupItem {
                id: format!("folder:{}", path.display()),
                risk: if looks_microsoft(&command) { Risk::High } else { Risk::Medium },
                exists: true,
                enabled: true,
                locked: false,
                name,
                command,
                location: location.into(),
                group: StartupGroup::Logon,
                kind: StartupKind::Folder { path },
            }
        })
        .collect()
}

fn schtasks(args: &[&str]) -> Result<String, String> {
    let out = Command::new("schtasks")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn list_tasks() -> Vec<StartupItem> {
    let Ok(text) = schtasks(&["/Query", "/FO", "CSV", "/NH"]) else { return Vec::new() };
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split("\",\"").map(|s| s.trim_matches('"')).collect();
        if cols.len() < 3 {
            continue;
        }
        let name = cols[0].to_string();
        if name.eq_ignore_ascii_case("TaskName") || name.starts_with(r"\Microsoft\") {
            continue;
        }
        let status = cols[2].to_lowercase();
        let enabled = !status.contains("disabled");
        out.push(StartupItem {
            id: format!("task:{name}"),
            risk: if looks_microsoft(&name) { Risk::High } else { Risk::Low },
            exists: true,
            enabled,
            locked: false,
            command: name.clone(),
            location: "Scheduled task".into(),
            name,
            group: StartupGroup::Task,
            kind: StartupKind::Task { name: cols[0].to_string() },
        });
    }
    out
}

fn classes_path(wow64: bool, path: &str) -> String {
    if wow64 {
        path.replacen(r"Software\Classes\", r"Software\WOW6432Node\Classes\", 1)
            .replacen(r"SOFTWARE\Classes\", r"SOFTWARE\WOW6432Node\Classes\", 1)
    } else {
        path.to_string()
    }
}

fn looks_clsid(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('{') && t.ends_with('}') && t.len() >= 38
}

fn clsid_server(clsid: &str) -> Option<String> {
    let id = clsid.trim();
    if !looks_clsid(id) {
        return None;
    }
    let paths = [
        format!(r"Software\Classes\CLSID\{id}\InprocServer32"),
        format!(r"Software\WOW6432Node\Classes\CLSID\{id}\InprocServer32"),
    ];
    for machine in [false, true] {
        for path in &paths {
            if let Ok(key) = hive(machine).open_subkey_with_flags(path, KEY_READ) {
                if let Ok(value) = key.get_value::<String, _>("") {
                    if !value.trim().is_empty() {
                        return Some(value);
                    }
                }
            }
        }
    }
    None
}

fn handler_command(parent: &RegKey, key_name: &str) -> String {
    let clsid = parent
        .open_subkey_with_flags(key_name, KEY_READ)
        .ok()
        .and_then(|key| key.get_value::<String, _>("").ok())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| key_name.to_string());
    clsid_server(&clsid).unwrap_or(clsid)
}

fn explorer_roots() -> Vec<(bool, bool, String, &'static str)> {
    let mut out = Vec::new();
    for (path, location) in EXPLORER_HANDLERS {
        out.push((false, false, (*path).to_string(), *location));
        out.push((true, false, (*path).to_string(), *location));
        if path.contains(r"Software\Classes\") {
            out.push((true, true, classes_path(true, path), *location));
        } else if path.contains("ShellIconOverlayIdentifiers") {
            out.push((
                true,
                true,
                r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers".into(),
                *location,
            ));
        }
    }
    out
}

fn list_explorer() -> Vec<StartupItem> {
    let mut out = Vec::new();
    for (machine, wow64, path, location) in explorer_roots() {
        let Ok(parent) = hive(machine).open_subkey_with_flags(&path, KEY_READ) else { continue };
        for key_name in parent.enum_keys().flatten() {
            let command = handler_command(&parent, &key_name);
            let hive_name = if machine { "HKLM" } else { "HKCU" };
            let wow = if wow64 { " 32-bit" } else { "" };
            out.push(StartupItem {
                id: format!("explorer:{}:{}:{path}:{key_name}", machine as u8, wow64 as u8),
                risk: if machine || looks_microsoft(&format!("{key_name} {command}")) { Risk::High } else { Risk::Medium },
                exists: target_exists(&command) || looks_clsid(&command),
                enabled: true,
                locked: false,
                command,
                location: format!("{hive_name} {location}{wow}"),
                name: key_name.clone(),
                group: StartupGroup::Explorer,
                kind: StartupKind::Explorer { machine, wow64, path: path.clone(), key: key_name },
            });
        }
    }
    out
}

fn backup_name(backup: &Backup) -> Option<String> {
    Some(match &backup.kind {
        StartupKind::Run { name, .. } | StartupKind::PolicyRun { name, .. } | StartupKind::Winlogon { name } => name.clone(),
        StartupKind::Folder { path } => path.file_name()?.to_string_lossy().into_owned(),
        StartupKind::Task { name } => name.clone(),
        StartupKind::Explorer { key, .. } => key.clone(),
    })
}

fn list_disabled_backups() -> Vec<StartupItem> {
    let dir = crate::brand::data_dir().join("startup-backups");
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let text = fs::read_to_string(e.path()).ok()?;
            let backup: Backup = serde_json::from_str(&text).ok()?;
            let name = backup_name(&backup)?;
            let group = match backup.kind {
                StartupKind::Task { .. } => StartupGroup::Task,
                StartupKind::Explorer { .. } => StartupGroup::Explorer,
                _ => StartupGroup::Logon,
            };
            Some(StartupItem {
                id: format!("backup:{}", e.file_name().to_string_lossy()),
                exists: target_exists(&backup.command),
                enabled: false,
                locked: false,
                risk: Risk::Medium,
                command: backup.command,
                location: "Disabled by DiskWise".into(),
                name,
                group,
                kind: backup.kind,
            })
        })
        .collect()
}

fn set_stage(state: Option<&Arc<Mutex<StartupState>>>, text: &str) {
    if let Some(state) = state {
        lock(state).stage = text.into();
    }
}

fn collect(state: Option<&Arc<Mutex<StartupState>>>) -> Vec<StartupItem> {
    let mut items = Vec::new();
    set_stage(state, "Reading Run keys");
    items.extend(list_run(false, false));
    items.extend(list_run(false, true));
    items.extend(list_run(true, false));
    items.extend(list_policy_run(false));
    items.extend(list_policy_run(true));
    set_stage(state, "Reading Winlogon");
    items.extend(list_winlogon());
    set_stage(state, "Reading startup folders");
    items.extend(list_folder(
        user_profile().join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup"),
        "Startup folder",
    ));
    items.extend(list_folder(
        PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()))
            .join(r"Microsoft\Windows\Start Menu\Programs\StartUp"),
        "Common startup folder",
    ));
    set_stage(state, "Querying scheduled tasks");
    items.extend(list_tasks());
    set_stage(state, "Reading Explorer add-ons");
    items.extend(list_explorer());
    set_stage(state, "Reading disabled items");
    items.extend(list_disabled_backups());
    items.sort_by(|a, b| {
        group_order(a.group)
            .cmp(&group_order(b.group))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

fn group_order(group: StartupGroup) -> u8 {
    match group {
        StartupGroup::Logon => 0,
        StartupGroup::Task => 1,
        StartupGroup::Explorer => 2,
    }
}

pub fn run_list(state: Arc<Mutex<StartupState>>, generation: u64) {
    let items = collect(Some(&state));
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.stage.clear();
    s.result = Some(items);
}

fn backup_path(id: &str) -> PathBuf {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    crate::brand::data_dir().join("startup-backups").join(format!("{safe}.json"))
}

fn write_backup(id: &str, backup: &Backup) -> Result<String, String> {
    let path = backup_path(id);
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(backup).map_err(|e| e.to_string())?;
    fs::write(&path, &text).map_err(|e| e.to_string())?;
    Ok(text)
}

fn explorer_parent(machine: bool, path: &str, access: u32) -> Result<RegKey, String> {
    hive(machine).open_subkey_with_flags(path, access).map_err(|e| {
        if machine {
            format!("Changing a system Explorer add-on needs administrator rights: {e}")
        } else {
            e.to_string()
        }
    })
}

fn read_values(key: &RegKey) -> Result<Vec<SavedValue>, String> {
    let mut values = Vec::new();
    for item in key.enum_values().flatten() {
        let raw = key.get_raw_value(&item.0).map_err(|e| e.to_string())?;
        values.push(SavedValue { name: item.0, vtype: type_code(raw.vtype), bytes: raw.bytes });
    }
    Ok(values)
}

pub fn disable(item: &StartupItem) -> Result<(), String> {
    if item.locked {
        return Err("Winlogon entries stay on. Changing them can stop Windows from signing in.".into());
    }
    if !item.enabled {
        return Err("This item is already disabled.".into());
    }
    let mut backup = Backup {
        kind: item.kind.clone(),
        command: item.command.clone(),
        raw: None,
        expandable: false,
        moved_to: None,
        values: Vec::new(),
    };
    match &item.kind {
        StartupKind::Run { machine, once, name } => {
            let key = run_key(*machine, *once, KEY_READ | KEY_SET_VALUE).map_err(|e| {
                if *machine {
                    format!("Disabling a system startup item needs administrator rights: {e}")
                } else {
                    e.to_string()
                }
            })?;
            let value = key.get_raw_value(name).map_err(|e| e.to_string())?;
            backup.raw = Some(value.bytes.clone());
            backup.expandable = value.vtype == REG_EXPAND_SZ;
            let text = write_backup(&item.id, &backup)?;
            key.delete_value(name).map_err(|e| e.to_string())?;
            record(item, text)?;
        }
        StartupKind::PolicyRun { machine, name } => {
            let key = policy_run_key(*machine, KEY_READ | KEY_SET_VALUE).map_err(|e| {
                if *machine {
                    format!("Disabling a system startup item needs administrator rights: {e}")
                } else {
                    e.to_string()
                }
            })?;
            let value = key.get_raw_value(name).map_err(|e| e.to_string())?;
            backup.raw = Some(value.bytes.clone());
            backup.expandable = value.vtype == REG_EXPAND_SZ;
            let text = write_backup(&item.id, &backup)?;
            key.delete_value(name).map_err(|e| e.to_string())?;
            record(item, text)?;
        }
        StartupKind::Folder { path } => {
            fs::create_dir_all(disabled_dir()).map_err(|e| e.to_string())?;
            let dest = disabled_dir().join(path.file_name().unwrap_or_default());
            fs::rename(path, &dest).map_err(|e| e.to_string())?;
            backup.moved_to = Some(dest);
            let text = write_backup(&item.id, &backup)?;
            record(item, text)?;
        }
        StartupKind::Task { name } => {
            schtasks(&["/Change", "/TN", name, "/DISABLE"])?;
            let text = write_backup(&item.id, &backup)?;
            record(item, text)?;
        }
        StartupKind::Explorer { machine, path, key, .. } => {
            let parent = explorer_parent(*machine, path, KEY_READ | KEY_WRITE)?;
            let sub = parent.open_subkey_with_flags(key, KEY_READ).map_err(|e| e.to_string())?;
            backup.values = read_values(&sub)?;
            let text = write_backup(&item.id, &backup)?;
            parent.delete_subkey_all(key).map_err(|e| e.to_string())?;
            record(item, text)?;
        }
        StartupKind::Winlogon { .. } => {
            return Err("Winlogon entries stay on. Changing them can stop Windows from signing in.".into());
        }
    }
    Ok(())
}

fn same_kind(a: &StartupKind, b: &StartupKind) -> bool {
    match (a, b) {
        (StartupKind::Run { machine: a, once: b, name: c }, StartupKind::Run { machine: d, once: e, name: f }) => {
            a == d && b == e && c == f
        }
        (StartupKind::Folder { path: a }, StartupKind::Folder { path: b }) => a == b,
        (StartupKind::Task { name: a }, StartupKind::Task { name: b }) => a == b,
        (StartupKind::PolicyRun { machine: a, name: b }, StartupKind::PolicyRun { machine: c, name: d }) => a == c && b == d,
        (
            StartupKind::Explorer { machine: a, wow64: b, path: c, key: d },
            StartupKind::Explorer { machine: e, wow64: f, path: g, key: h },
        ) => a == e && b == f && c == g && d == h,
        (StartupKind::Winlogon { name: a }, StartupKind::Winlogon { name: b }) => a == b,
        _ => false,
    }
}

pub fn enable(item: &StartupItem) -> Result<(), String> {
    let dir = crate::brand::data_dir().join("startup-backups");
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let Ok(text) = fs::read_to_string(entry.path()) else { continue };
        let Ok(backup) = serde_json::from_str::<Backup>(&text) else { continue };
        if same_kind(&backup.kind, &item.kind) {
            restore_backup(&text)?;
            let _ = fs::remove_file(entry.path());
            return Ok(());
        }
    }
    Err("The startup backup is missing.".into())
}

pub fn restore_backup(text: &str) -> Result<(), String> {
    let backup: Backup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match backup.kind {
        StartupKind::Run { machine, once, name } => {
            let key = run_key(machine, once, KEY_SET_VALUE).map_err(|e| e.to_string())?;
            let bytes = backup.raw.ok_or("The startup backup has no value.")?;
            let vtype = if backup.expandable { REG_EXPAND_SZ } else { REG_SZ };
            key.set_raw_value(&name, &RegValue { bytes, vtype }).map_err(|e| e.to_string())?;
        }
        StartupKind::PolicyRun { machine, name } => {
            let key = policy_run_key(machine, KEY_SET_VALUE).map_err(|e| e.to_string())?;
            let bytes = backup.raw.ok_or("The startup backup has no value.")?;
            let vtype = if backup.expandable { REG_EXPAND_SZ } else { REG_SZ };
            key.set_raw_value(&name, &RegValue { bytes, vtype }).map_err(|e| e.to_string())?;
        }
        StartupKind::Folder { path } => {
            let from = backup.moved_to.ok_or("The startup backup has no file.")?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::rename(from, path).map_err(|e| e.to_string())?;
        }
        StartupKind::Task { name } => {
            schtasks(&["/Change", "/TN", &name, "/ENABLE"])?;
        }
        StartupKind::Explorer { machine, path, key, .. } => {
            let parent = explorer_parent(machine, &path, KEY_WRITE)?;
            let (sub, _) = parent.create_subkey(&key).map_err(|e| e.to_string())?;
            for value in backup.values {
                sub.set_raw_value(&value.name, &RegValue { bytes: value.bytes, vtype: type_from(value.vtype) })
                    .map_err(|e| e.to_string())?;
            }
        }
        StartupKind::Winlogon { .. } => {
            return Err("Winlogon entries are not changed by DiskWise.".into());
        }
    }
    Ok(())
}

fn record(item: &StartupItem, backup: String) -> Result<(), String> {
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: item.name.clone(),
        action: Action::StartupOff,
        from: PathBuf::from(&item.command),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::Startup { backup }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsoft_startup_is_high_risk() {
        assert!(looks_microsoft(r"C:\Windows\System32\SecurityHealthSystray.exe"));
        assert!(!looks_microsoft(r"C:\Users\me\scoop\apps\foo\foo.exe"));
    }

    #[test]
    fn clsid_text_is_recognized() {
        assert!(looks_clsid("{90AA3A4E-1CBA-4233-B8BB-535773D48449}"));
        assert!(!looks_clsid("Open With"));
    }

    #[test]
    fn explorer_handler_can_be_disabled_and_restored() {
        let path = r"Software\Classes\*\shellex\ContextMenuHandlers";
        let key_name = "DiskWiseStartupTest";
        let parent = hive(false).create_subkey(path).unwrap().0;
        let _ = parent.delete_subkey_all(key_name);
        let (sub, _) = parent.create_subkey(key_name).unwrap();
        sub.set_value("", &"{00000000-0000-0000-0000-00000000D15C}").unwrap();
        let item = StartupItem {
            id: "explorer:test".into(),
            name: key_name.into(),
            command: "{00000000-0000-0000-0000-00000000D15C}".into(),
            location: "HKCU Explorer · files".into(),
            enabled: true,
            exists: true,
            locked: false,
            risk: Risk::Medium,
            group: StartupGroup::Explorer,
            kind: StartupKind::Explorer { machine: false, wow64: false, path: path.into(), key: key_name.into() },
        };
        disable(&item).unwrap();
        assert!(parent.open_subkey(key_name).is_err());
        let mut disabled = item.clone();
        disabled.enabled = false;
        enable(&disabled).unwrap();
        let restored = parent.open_subkey(key_name).unwrap();
        let value: String = restored.get_value("").unwrap();
        assert_eq!(value, "{00000000-0000-0000-0000-00000000D15C}");
        let _ = parent.delete_subkey_all(key_name);
        if let Ok(entries) = history::load() {
            for entry in entries.into_iter().filter(|e| e.title == key_name) {
                let _ = history::remove(entry.id);
            }
        }
    }

    #[test]
    fn explorer_scan_finds_windows_handlers() {
        let items = list_explorer();
        assert!(items.iter().any(|i| i.group == StartupGroup::Explorer));
        assert!(items.iter().any(|i| i.name == "Open With" || i.location.contains("Explorer")));
    }

    #[test]
    fn winlogon_entries_stay_locked() {
        let items = list_winlogon();
        assert!(items.iter().any(|i| i.name == "Shell" && i.locked));
        let shell = items.into_iter().find(|i| i.name == "Shell").unwrap();
        assert!(disable(&shell).is_err());
    }
}
