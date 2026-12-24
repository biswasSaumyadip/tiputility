//! List advertising ID, diagnostic data, and related privacy switches.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
use winreg::RegKey;

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action};
use crate::retarget::Change;
use crate::winutil::{is_admin, now_string};

const ADVERTISING: &str = r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo";
const PRIVACY: &str = r"Software\Microsoft\Windows\CurrentVersion\Privacy";
const TIPC: &str = r"Software\Microsoft\Input\TIPC";
const CPSS_ADS: &str = r"Software\Microsoft\Windows\CurrentVersion\CPSS\Store\AdvertisingInfo";
const CPSS_TAILORED: &str = r"Software\Microsoft\Windows\CurrentVersion\CPSS\Store\TailoredExperiencesWithDiagnosticDataEnabled";
const POLICY_TELEMETRY: &str = r"SOFTWARE\Policies\Microsoft\Windows\DataCollection";
const MACHINE_TELEMETRY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\DataCollection";
const EDITION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Advertising,
    Diagnostic,
    Tailored,
    Inking,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Advertising => "advertising-id",
            Self::Diagnostic => "diagnostic-data",
            Self::Tailored => "tailored-experiences",
            Self::Inking => "inking-typing",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TelemetryItem {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub detail: String,
    pub value: String,
    pub on: bool,
    pub locked: bool,
    pub lock_reason: String,
}

#[derive(Default)]
pub struct TelemetryState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<TelemetryItem>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    kind: String,
    old: u32,
    new: u32,
    cpss_old: Option<u32>,
}

pub fn run_list(state: Arc<Mutex<TelemetryState>>, generation: u64) {
    lock(&state).stage = "Reading privacy switches".into();
    let items = list();
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(items);
        slot.running = false;
        slot.stage.clear();
    }
}

pub fn list() -> Vec<TelemetryItem> {
    vec![advertising(), diagnostic(), tailored(), inking()]
}

pub fn set_on(item: &TelemetryItem, on: bool, dry_run: bool) -> Result<(), String> {
    if item.locked {
        return Err(if item.lock_reason.is_empty() {
            "This privacy switch stays protected.".into()
        } else {
            item.lock_reason.clone()
        });
    }
    if item.on == on {
        return Err("That privacy switch is already set that way.".into());
    }
    if dry_run {
        return Ok(());
    }
    let backup = apply(item.kind, on)?;
    record(item, on, backup)
}

pub fn restore_backup(text: &str) -> Result<(), String> {
    let backup: Backup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let kind = kind_from_id(&backup.kind)?;
    if current(kind)? != backup.new {
        return Err("This privacy switch was changed since, so it was left alone.".into());
    }
    write(kind, backup.old, backup.cpss_old)
}

fn advertising() -> TelemetryItem {
    let on = dword_hkcu(ADVERTISING, "Enabled").unwrap_or(1) != 0;
    let id = hkcu()
        .open_subkey_with_flags(ADVERTISING, KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("Id").ok())
        .filter(|id| !id.is_empty());
    let detail = match id {
        Some(id) => format!("Advertising ID {id}"),
        None => "Windows has no advertising ID stored for this account.".into(),
    };
    TelemetryItem {
        id: Kind::Advertising.id().into(),
        kind: Kind::Advertising,
        name: "Advertising ID".into(),
        detail,
        value: if on { "On".into() } else { "Off".into() },
        on,
        locked: false,
        lock_reason: String::new(),
    }
}

fn diagnostic() -> TelemetryItem {
    let policy = dword_hklm(POLICY_TELEMETRY, "AllowTelemetry");
    let machine = dword_hklm(MACHINE_TELEMETRY, "AllowTelemetry");
    let max = dword_hklm(MACHINE_TELEMETRY, "MaxTelemetryAllowed");
    let raw = policy.or(machine).unwrap_or(1);
    let level = effective_level(raw);
    let optional = level >= 3;
    let (locked, lock_reason) = diagnostic_lock(policy, max);
    TelemetryItem {
        id: Kind::Diagnostic.id().into(),
        kind: Kind::Diagnostic,
        name: "Diagnostic data".into(),
        detail: diagnostic_detail(level, policy.is_some(), max),
        value: if optional { "Optional".into() } else { "Required".into() },
        on: optional,
        locked,
        lock_reason,
    }
}

fn tailored() -> TelemetryItem {
    let on = dword_hkcu(PRIVACY, "TailoredExperiencesWithDiagnosticDataEnabled").unwrap_or(1) != 0;
    TelemetryItem {
        id: Kind::Tailored.id().into(),
        kind: Kind::Tailored,
        name: "Tailored experiences".into(),
        detail: "Lets Microsoft use diagnostic data for tips, ads, and recommendations.".into(),
        value: if on { "On".into() } else { "Off".into() },
        on,
        locked: false,
        lock_reason: String::new(),
    }
}

fn inking() -> TelemetryItem {
    let on = dword_hkcu(TIPC, "Enabled").unwrap_or(1) != 0;
    TelemetryItem {
        id: Kind::Inking.id().into(),
        kind: Kind::Inking,
        name: "Improve inking and typing".into(),
        detail: "Sends inking and typing samples to Microsoft.".into(),
        value: if on { "On".into() } else { "Off".into() },
        on,
        locked: false,
        lock_reason: String::new(),
    }
}

fn diagnostic_lock(policy: Option<u32>, max: Option<u32>) -> (bool, String) {
    if policy.is_some() {
        return (true, "Windows policy controls diagnostic data on this PC.".into());
    }
    if !is_admin() {
        return (true, "Changing diagnostic data needs administrator rights.".into());
    }
    if max.is_some_and(|value| value < 3) {
        return (true, "Windows is limiting this PC to required diagnostic data.".into());
    }
    (false, String::new())
}

fn diagnostic_detail(level: u32, policy: bool, max: Option<u32>) -> String {
    let mut text = match level {
        0 => "Diagnostic data is off.".to_string(),
        3 => "Windows is sending optional diagnostic data.".to_string(),
        _ => "Windows is sending required diagnostic data.".to_string(),
    };
    if policy {
        text.push_str(" A Windows policy is setting this.");
    } else if max.is_some_and(|value| value < 3) {
        text.push_str(" Optional diagnostic data is not allowed.");
    }
    text
}

fn effective_level(raw: u32) -> u32 {
    if raw == 0 && !enterprise_edition() {
        1
    } else {
        raw
    }
}

fn enterprise_edition() -> bool {
    hklm()
        .open_subkey_with_flags(EDITION, KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("EditionID").ok())
        .is_some_and(|edition| {
            let edition = edition.to_ascii_lowercase();
            edition.contains("enterprise") || edition.contains("education") || edition.contains("server")
        })
}

fn apply(kind: Kind, on: bool) -> Result<String, String> {
    let old = current(kind)?;
    let new = encode(kind, on);
    let cpss_old = cpss_value(kind);
    write(kind, new, Some(encode_flag(on)))?;
    serde_json::to_string(&Backup {
        kind: kind.id().into(),
        old,
        new,
        cpss_old,
    })
    .map_err(|e| e.to_string())
}

fn current(kind: Kind) -> Result<u32, String> {
    match kind {
        Kind::Advertising => Ok(dword_hkcu(ADVERTISING, "Enabled").unwrap_or(1)),
        Kind::Diagnostic => Ok(dword_hklm(MACHINE_TELEMETRY, "AllowTelemetry").unwrap_or(1)),
        Kind::Tailored => Ok(dword_hkcu(PRIVACY, "TailoredExperiencesWithDiagnosticDataEnabled").unwrap_or(1)),
        Kind::Inking => Ok(dword_hkcu(TIPC, "Enabled").unwrap_or(1)),
    }
}

fn encode(kind: Kind, on: bool) -> u32 {
    match kind {
        Kind::Diagnostic => {
            if on {
                3
            } else {
                1
            }
        }
        _ => encode_flag(on),
    }
}

fn encode_flag(on: bool) -> u32 {
    if on {
        1
    } else {
        0
    }
}

fn write(kind: Kind, value: u32, cpss: Option<u32>) -> Result<(), String> {
    match kind {
        Kind::Advertising => {
            write_hkcu(ADVERTISING, "Enabled", value)?;
            if cpss_value(kind).is_some() {
                write_hkcu(CPSS_ADS, "Value", cpss.unwrap_or(value.min(1)))?;
            }
        }
        Kind::Diagnostic => write_hklm(MACHINE_TELEMETRY, "AllowTelemetry", value)?,
        Kind::Tailored => {
            write_hkcu(PRIVACY, "TailoredExperiencesWithDiagnosticDataEnabled", value)?;
            if cpss_value(kind).is_some() {
                write_hkcu(CPSS_TAILORED, "Value", cpss.unwrap_or(value.min(1)))?;
            }
        }
        Kind::Inking => write_hkcu(TIPC, "Enabled", value)?,
    }
    Ok(())
}

fn cpss_value(kind: Kind) -> Option<u32> {
    match kind {
        Kind::Advertising => dword_hkcu(CPSS_ADS, "Value"),
        Kind::Tailored => dword_hkcu(CPSS_TAILORED, "Value"),
        _ => None,
    }
}

fn record(item: &TelemetryItem, on: bool, backup: String) -> Result<(), String> {
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: item.name.clone(),
        action: if on { Action::PrivacyOn } else { Action::PrivacyOff },
        from: item.detail.clone().into(),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::Telemetry { backup }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

fn kind_from_id(id: &str) -> Result<Kind, String> {
    match id {
        "advertising-id" => Ok(Kind::Advertising),
        "diagnostic-data" => Ok(Kind::Diagnostic),
        "tailored-experiences" => Ok(Kind::Tailored),
        "inking-typing" => Ok(Kind::Inking),
        _ => Err("That privacy switch is not allowed.".into()),
    }
}

fn dword_hkcu(path: &str, name: &str) -> Option<u32> {
    hkcu().open_subkey_with_flags(path, KEY_READ).ok()?.get_value(name).ok()
}

fn dword_hklm(path: &str, name: &str) -> Option<u32> {
    hklm().open_subkey_with_flags(path, KEY_READ).ok()?.get_value(name).ok()
}

fn write_hkcu(path: &str, name: &str, value: u32) -> Result<(), String> {
    if !allowed_hkcu(path, name, value) {
        return Err("That privacy value is not allowed.".into());
    }
    let key = hkcu()
        .create_subkey_with_flags(path, KEY_WRITE)
        .map_err(|_| "Windows would not let DiskWise change this privacy switch.".to_string())?
        .0;
    key.set_value(name, &value).map_err(|e| e.to_string())
}

fn write_hklm(path: &str, name: &str, value: u32) -> Result<(), String> {
    if path != MACHINE_TELEMETRY || name != "AllowTelemetry" || !matches!(value, 1 | 3) {
        return Err("That diagnostic data value is not allowed.".into());
    }
    if !is_admin() {
        return Err("Changing diagnostic data needs administrator rights.".into());
    }
    let key = hklm()
        .open_subkey_with_flags(path, KEY_WRITE)
        .map_err(|_| "Windows would not let DiskWise change diagnostic data.".to_string())?;
    key.set_value(name, &value).map_err(|e| e.to_string())
}

fn allowed_hkcu(path: &str, name: &str, value: u32) -> bool {
    matches!(value, 0 | 1)
        && matches!(
            (path, name),
            (ADVERTISING, "Enabled")
                | (CPSS_ADS, "Value")
                | (PRIVACY, "TailoredExperiencesWithDiagnosticDataEnabled")
                | (CPSS_TAILORED, "Value")
                | (TIPC, "Enabled")
        )
}

fn hkcu() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

fn hklm() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_advertising_id_and_diagnostic_data() {
        let items = list();
        assert!(items.iter().any(|item| item.id == "advertising-id"));
        assert!(items.iter().any(|item| item.id == "diagnostic-data"));
        assert!(items.iter().any(|item| item.id == "tailored-experiences"));
        assert!(items.iter().any(|item| item.id == "inking-typing"));
    }

    #[test]
    fn diagnostic_data_stays_locked_without_a_free_policy() {
        let item = diagnostic();
        if item.locked {
            assert!(set_on(&item, !item.on, true).is_err());
        }
    }

    #[test]
    fn advertising_id_change_can_be_restored() {
        let original = advertising();
        let result: Result<(), String> = (|| {
            set_on(&original, !original.on, false)?;
            let changed = advertising();
            if changed.on == original.on {
                return Err("Advertising ID did not change.".into());
            }
            let entries = history::load().map_err(|e| e.to_string())?;
            let backup = entries
                .iter()
                .rev()
                .find(|entry| entry.title == "Advertising ID")
                .and_then(|entry| entry.changes.first())
                .and_then(|change| match change {
                    Change::Telemetry { backup } => Some(backup.clone()),
                    _ => None,
                })
                .ok_or_else(|| "History backup was missing.".to_string())?;
            restore_backup(&backup)?;
            if advertising().on != original.on {
                return Err("Advertising ID was not restored.".into());
            }
            Ok(())
        })();
        if advertising().on != original.on {
            let _ = set_on(&advertising(), original.on, false);
        }
        result.expect("advertising ID roundtrip");
    }
}
