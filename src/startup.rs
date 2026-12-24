//! List startup items and disable them with a backup that History can restore.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ};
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum StartupKind {
    Run { machine: bool, once: bool, name: String },
    Folder { path: PathBuf },
    Task { name: String },
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub location: String,
    pub enabled: bool,
    pub exists: bool,
    pub risk: Risk,
    pub kind: StartupKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    kind: StartupKind,
    command: String,
    raw: Option<Vec<u8>>,
    expandable: bool,
    moved_to: Option<PathBuf>,
}

fn run_key(machine: bool, once: bool, access: u32) -> std::io::Result<RegKey> {
    let hive = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    let path = if once {
        r"Software\Microsoft\Windows\CurrentVersion\RunOnce"
    } else {
        r"Software\Microsoft\Windows\CurrentVersion\Run"
    };
    RegKey::predef(hive).open_subkey_with_flags(path, access)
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
            risk,
            kind: StartupKind::Run { machine, once, name },
        });
    }
    out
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
                name,
                command,
                location: location.into(),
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
            command: name.clone(),
            location: "Scheduled task".into(),
            name,
            kind: StartupKind::Task { name: cols[0].to_string() },
        });
    }
    out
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
            let name = match &backup.kind {
                StartupKind::Run { name, .. } => name.clone(),
                StartupKind::Folder { path } => path.file_name()?.to_string_lossy().into_owned(),
                StartupKind::Task { name } => name.clone(),
            };
            Some(StartupItem {
                id: format!("backup:{}", e.file_name().to_string_lossy()),
                exists: target_exists(&backup.command),
                enabled: false,
                risk: Risk::Medium,
                command: backup.command,
                location: "Disabled by DiskWise".into(),
                name,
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
    set_stage(state, "Reading disabled items");
    items.extend(list_disabled_backups());
    items.sort_by_key(|i| i.name.to_lowercase());
    items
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

pub fn disable(item: &StartupItem) -> Result<(), String> {
    if !item.enabled {
        return Err("This item is already disabled.".into());
    }
    let mut backup = Backup {
        kind: item.kind.clone(),
        command: item.command.clone(),
        raw: None,
        expandable: false,
        moved_to: None,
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
    }
    Ok(())
}

pub fn enable(item: &StartupItem) -> Result<(), String> {
    let dir = crate::brand::data_dir().join("startup-backups");
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let Ok(text) = fs::read_to_string(entry.path()) else { continue };
        let Ok(backup) = serde_json::from_str::<Backup>(&text) else { continue };
        let same = match (&backup.kind, &item.kind) {
            (StartupKind::Run { machine: a, once: b, name: c }, StartupKind::Run { machine: d, once: e, name: f }) => {
                a == d && b == e && c == f
            }
            (StartupKind::Folder { path: a }, StartupKind::Folder { path: b }) => a == b,
            (StartupKind::Task { name: a }, StartupKind::Task { name: b }) => a == b,
            _ => false,
        };
        if same {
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
}
