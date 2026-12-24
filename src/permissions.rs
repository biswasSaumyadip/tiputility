//! List Windows app permissions and change them with a backup History can restore.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::UI::Shell::SHLoadIndirectString;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action};
use crate::retarget::Change;
use crate::winutil::{now_string, wide};

const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
const NOTIFY: &str = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
const PUSH: &str = r"Software\Microsoft\Windows\CurrentVersion\PushNotifications";
const APPX: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    Camera,
    Microphone,
    Location,
    Notifications,
}

pub const CAPABILITIES: [Capability; 4] = [
    Capability::Camera,
    Capability::Microphone,
    Capability::Location,
    Capability::Notifications,
];

impl Capability {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::Location => "Location",
            Self::Notifications => "Notifications",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Camera => 0,
            Self::Microphone => 1,
            Self::Location => 2,
            Self::Notifications => 3,
        }
    }

    pub fn supports_ask(self) -> bool {
        !matches!(self, Self::Notifications)
    }

    fn consent_name(self) -> Option<&'static str> {
        match self {
            Self::Camera => Some("webcam"),
            Self::Microphone => Some("microphone"),
            Self::Location => Some("location"),
            Self::Notifications => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Allow,
    Deny,
    Prompt,
}

impl Access {
    pub fn label(self) -> &'static str {
        match self {
            Self::Allow => "Enable",
            Self::Deny => "Disable",
            Self::Prompt => "Ask",
        }
    }

    pub fn choices(capability: Capability, master: bool) -> &'static [Access] {
        if master || !capability.supports_ask() {
            &[Access::Allow, Access::Deny]
        } else {
            &[Access::Allow, Access::Prompt, Access::Deny]
        }
    }

    fn from_text(value: &str) -> Self {
        match value {
            "Deny" => Self::Deny,
            "Prompt" => Self::Prompt,
            _ => Self::Allow,
        }
    }

    fn as_text(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Deny => "Deny",
            Self::Prompt => "Prompt",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Global { capability: Capability },
    DesktopMaster { capability: Capability },
    Packaged { capability: Capability, family: String },
    Desktop { capability: Capability, keys: Vec<String> },
    NotifyGlobal,
    NotifyApp { id: String },
}

#[derive(Clone, Debug)]
pub struct PermissionItem {
    pub id: String,
    pub capability: Capability,
    pub name: String,
    pub detail: String,
    pub access: Access,
    pub target: Target,
    pub locked: bool,
    pub lock_reason: String,
}

#[derive(Clone, Debug)]
pub struct PermissionRow {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub slots: [Option<PermissionItem>; 4],
}

#[derive(Clone, Debug, Default)]
pub struct PermissionBoard {
    pub account: Option<PermissionRow>,
    pub desktop: Option<PermissionRow>,
    pub apps: Vec<PermissionRow>,
}

#[derive(Default)]
pub struct PermissionState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<PermissionItem>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    target: BackupTarget,
    old: String,
    new: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum BackupTarget {
    Consent { path: String },
    ConsentMany { paths: Vec<String> },
    NotifyGlobal,
    NotifyApp { id: String },
}

pub fn run_list(state: Arc<Mutex<PermissionState>>, generation: u64) {
    lock(&state).stage = "Reading app permissions".into();
    let items = list();
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(items);
        slot.running = false;
        slot.stage.clear();
    }
}

pub fn list() -> Vec<PermissionItem> {
    let names = packaged_names();
    let mut out = Vec::new();
    for capability in [Capability::Camera, Capability::Microphone, Capability::Location] {
        out.extend(list_capability(capability, &names));
    }
    out.extend(list_notifications(&names));
    out
}

pub fn board(items: &[PermissionItem]) -> PermissionBoard {
    let mut account = empty_row("account", "This PC", "Master switches for this account.");
    let mut desktop = empty_row("desktop", "Desktop apps", "Lets desktop programs use the camera, microphone, and location.");
    let mut apps: Vec<PermissionRow> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    for item in items {
        match &item.target {
            Target::Global { .. } | Target::NotifyGlobal => {
                place(&mut account, item.clone());
            }
            Target::DesktopMaster { .. } => {
                place(&mut desktop, item.clone());
            }
            Target::Packaged { family, .. } => {
                let key = format!("pkg:{}", family.to_lowercase());
                let row = row_mut(&mut apps, &mut index, key, item.name.clone(), family.clone());
                place(row, item.clone());
            }
            Target::Desktop { .. } => {
                let key = format!("exe:{}", item.name.to_lowercase());
                let row = row_mut(&mut apps, &mut index, key, item.name.clone(), item.detail.clone());
                place(row, item.clone());
            }
            Target::NotifyApp { id } => {
                if let Some(family) = notify_family(id) {
                    let key = format!("pkg:{}", family.to_lowercase());
                    if let Some(&i) = index.get(&key) {
                        if apps[i].slots[Capability::Notifications.index()].is_none() {
                            place(&mut apps[i], item.clone());
                            continue;
                        }
                    } else {
                        let row = row_mut(&mut apps, &mut index, key, item.name.clone(), family.to_string());
                        place(row, item.clone());
                        continue;
                    }
                } else if let Some(i) = desktop_match(&apps, id) {
                    if apps[i].slots[Capability::Notifications.index()].is_none() {
                        place(&mut apps[i], item.clone());
                        continue;
                    }
                }
                let key = format!("notify:{}", id.to_lowercase());
                let row = row_mut(&mut apps, &mut index, key, item.name.clone(), item.detail.clone());
                place(row, item.clone());
            }
        }
    }

    apps.retain(|row| row.slots.iter().any(Option::is_some));
    apps.sort_by(|a, b| {
        let a_device = a.slots[..3].iter().any(Option::is_some);
        let b_device = b.slots[..3].iter().any(Option::is_some);
        b_device.cmp(&a_device).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    PermissionBoard {
        account: account.slots.iter().any(Option::is_some).then_some(account),
        desktop: desktop.slots.iter().any(Option::is_some).then_some(desktop),
        apps,
    }
}

fn empty_row(id: &str, name: &str, detail: &str) -> PermissionRow {
    PermissionRow {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        slots: [None, None, None, None],
    }
}

fn row_mut<'a>(
    apps: &'a mut Vec<PermissionRow>,
    index: &mut HashMap<String, usize>,
    key: String,
    name: String,
    detail: String,
) -> &'a mut PermissionRow {
    let i = if let Some(&i) = index.get(&key) {
        i
    } else {
        let i = apps.len();
        apps.push(empty_row(&key, &name, &detail));
        index.insert(key, i);
        i
    };
    &mut apps[i]
}

fn place(row: &mut PermissionRow, item: PermissionItem) {
    let slot = item.capability.index();
    if row.slots[slot].is_none() {
        if row.detail.is_empty() {
            row.detail = item.detail.clone();
        }
        if row.name.is_empty() || row.name == row.detail {
            row.name = item.name.clone();
        }
        row.slots[slot] = Some(item);
    }
}

fn notify_family(id: &str) -> Option<&str> {
    id.split_once('!').map(|(family, _)| family).filter(|family| !family.is_empty() && !family.contains(".."))
}

fn desktop_match(apps: &[PermissionRow], notify_id: &str) -> Option<usize> {
    let needle = notify_id.to_lowercase();
    let mut found = None;
    for (i, row) in apps.iter().enumerate() {
        if !row.id.starts_with("exe:") {
            continue;
        }
        let exe = row.name.to_lowercase();
        let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
        if needle == exe || needle == stem {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
    }
    found
}

fn list_capability(capability: Capability, names: &HashMap<String, String>) -> Vec<PermissionItem> {
    let Some(consent) = capability.consent_name() else { return Vec::new() };
    let machine_deny = machine_denied(consent);
    let lock_reason = if machine_deny {
        "Windows has turned this off for this PC. Changing it needs administrator rights.".into()
    } else {
        String::new()
    };
    let mut out = Vec::new();
    let user_path = format!(r"{CONSENT}\{consent}");
    if let Some(access) = read_consent(&user_path) {
        out.push(PermissionItem {
            id: format!("{}:global", capability.label().to_lowercase()),
            capability,
            name: format!("{} access", capability.label()),
            detail: "Master switch for this account.".into(),
            access,
            target: Target::Global { capability },
            locked: machine_deny,
            lock_reason: lock_reason.clone(),
        });
    }
    let desktop_path = format!(r"{user_path}\NonPackaged");
    if let Some(access) = read_consent(&desktop_path) {
        out.push(PermissionItem {
            id: format!("{}:desktop", capability.label().to_lowercase()),
            capability,
            name: format!("Desktop apps · {}", capability.label()),
            detail: "Lets desktop programs use this device.".into(),
            access,
            target: Target::DesktopMaster { capability },
            locked: machine_deny,
            lock_reason: lock_reason.clone(),
        });
    }
    let Ok(root) = hkcu().open_subkey_with_flags(&user_path, KEY_READ) else { return out };
    for family in root.enum_keys().flatten() {
        if family.eq_ignore_ascii_case("NonPackaged") {
            continue;
        }
        let path = format!(r"{user_path}\{family}");
        let Some(access) = read_consent(&path) else { continue };
        let name = names.get(&family).cloned().unwrap_or_else(|| pretty_family(&family));
        out.push(PermissionItem {
            id: format!("{}:pkg:{family}", capability.label().to_lowercase()),
            capability,
            name,
            detail: family.clone(),
            access,
            target: Target::Packaged { capability, family },
            locked: machine_deny,
            lock_reason: lock_reason.clone(),
        });
    }
    out.extend(list_desktop(capability, &desktop_path, machine_deny, &lock_reason));
    out
}

fn list_desktop(capability: Capability, desktop_path: &str, locked: bool, lock_reason: &str) -> Vec<PermissionItem> {
    let Ok(root) = hkcu().open_subkey_with_flags(desktop_path, KEY_READ) else { return Vec::new() };
    let mut groups: HashMap<String, DesktopGroup> = HashMap::new();
    for key in root.enum_keys().flatten() {
        if key.eq_ignore_ascii_case("Executables") || key.contains("..") {
            continue;
        }
        let Some(path) = decode_nonpackaged(&key) else { continue };
        let Ok(sub) = root.open_subkey_with_flags(&key, KEY_READ) else { continue };
        let value = sub.get_value::<String, _>("Value").unwrap_or_default();
        let last = sub.get_value::<u64, _>("LastUsedTimeStart").unwrap_or(0);
        if value.is_empty() && last == 0 {
            continue;
        }
        let exe = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.clone());
        let group = groups.entry(exe.to_lowercase()).or_insert_with(|| DesktopGroup {
            exe: exe.clone(),
            path: path.clone(),
            last,
            keys: Vec::new(),
            access: Access::Allow,
            explicit: false,
        });
        group.keys.push(key);
        if last >= group.last {
            group.last = last;
            group.path = path;
            group.exe = exe;
        }
        if !value.is_empty() {
            group.access = Access::from_text(&value);
            group.explicit = true;
        }
    }
    let mut out: Vec<PermissionItem> = groups
        .into_values()
        .map(|group| {
            let extra = if group.keys.len() > 1 {
                format!("  · {} copies", group.keys.len())
            } else {
                String::new()
            };
            PermissionItem {
                id: format!("{}:exe:{}", capability.label().to_lowercase(), group.exe.to_lowercase()),
                capability,
                name: group.exe,
                detail: format!("{}{extra}", group.path.display()),
                access: if group.explicit { group.access } else { Access::Allow },
                target: Target::Desktop { capability, keys: group.keys },
                locked,
                lock_reason: lock_reason.into(),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

struct DesktopGroup {
    exe: String,
    path: PathBuf,
    last: u64,
    keys: Vec<String>,
    access: Access,
    explicit: bool,
}

fn list_notifications(names: &HashMap<String, String>) -> Vec<PermissionItem> {
    let mut out = Vec::new();
    let global_on = hkcu()
        .open_subkey_with_flags(PUSH, KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<u32, _>("ToastEnabled").ok())
        .unwrap_or(1)
        != 0;
    out.push(PermissionItem {
        id: "notifications:global".into(),
        capability: Capability::Notifications,
        name: "Notifications".into(),
        detail: "Master switch for this account.".into(),
        access: if global_on { Access::Allow } else { Access::Deny },
        target: Target::NotifyGlobal,
        locked: false,
        lock_reason: String::new(),
    });
    let Ok(root) = hkcu().open_subkey_with_flags(NOTIFY, KEY_READ) else { return out };
    let mut apps = Vec::new();
    for id in root.enum_keys().flatten() {
        if id.contains("..") {
            continue;
        }
        let Ok(sub) = root.open_subkey_with_flags(&id, KEY_READ) else { continue };
        let enabled = sub.get_value::<u32, _>("Enabled").unwrap_or(1) != 0;
        let locked = id.starts_with("Windows.");
        apps.push(PermissionItem {
            id: format!("notifications:app:{id}"),
            capability: Capability::Notifications,
            name: notify_name(&id, names),
            detail: id.clone(),
            access: if enabled { Access::Allow } else { Access::Deny },
            target: Target::NotifyApp { id },
            locked,
            lock_reason: if locked { "Windows notification senders stay protected.".into() } else { String::new() },
        });
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out.extend(apps);
    out
}

pub fn set_access(item: &PermissionItem, want: Access, dry_run: bool) -> Result<(), String> {
    if item.locked {
        return Err(if item.lock_reason.is_empty() {
            "This permission stays protected.".into()
        } else {
            item.lock_reason.clone()
        });
    }
    if want == Access::Prompt && !item.capability.supports_ask() {
        return Err("Windows notifications can only be enabled or disabled.".into());
    }
    if item.access == want {
        return Err("That permission is already set that way.".into());
    }
    if dry_run {
        return Ok(());
    }
    let backup = apply_target(&item.target, want)?;
    record(item, want, backup)
}

pub fn restore_backup(text: &str) -> Result<(), String> {
    let backup: Backup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let current = current_value(&backup.target)?;
    if current != backup.new {
        return Err("This permission was changed since, so it was left alone.".into());
    }
    write_value(&backup.target, &backup.old)
}

fn apply_target(target: &Target, want: Access) -> Result<String, String> {
    let backup_target = backup_target(target)?;
    let old = current_value(&backup_target)?;
    let new = match backup_target {
        BackupTarget::NotifyGlobal | BackupTarget::NotifyApp { .. } => {
            if want == Access::Allow { "1".to_string() } else { "0".to_string() }
        }
        _ => want.as_text().to_string(),
    };
    write_value(&backup_target, &new)?;
    serde_json::to_string(&Backup { target: backup_target, old, new }).map_err(|e| e.to_string())
}

fn backup_target(target: &Target) -> Result<BackupTarget, String> {
    Ok(match target {
        Target::Global { capability } => BackupTarget::Consent { path: consent_path(*capability, None)? },
        Target::DesktopMaster { capability } => BackupTarget::Consent { path: consent_path(*capability, Some("NonPackaged"))? },
        Target::Packaged { capability, family } => {
            if family.contains("..") || family.contains('\\') {
                return Err("That app permission path is not allowed.".into());
            }
            BackupTarget::Consent { path: consent_path(*capability, Some(family))? }
        }
        Target::Desktop { capability, keys } => {
            let consent = capability.consent_name().ok_or("That permission is not available.")?;
            let mut paths = Vec::new();
            for key in keys {
                if decode_nonpackaged(key).is_none() {
                    return Err("That desktop app path is not allowed.".into());
                }
                paths.push(format!(r"{CONSENT}\{consent}\NonPackaged\{key}"));
            }
            BackupTarget::ConsentMany { paths }
        }
        Target::NotifyGlobal => BackupTarget::NotifyGlobal,
        Target::NotifyApp { id } => {
            if id.contains("..") || id.contains('\\') {
                return Err("That notification app is not allowed.".into());
            }
            BackupTarget::NotifyApp { id: id.clone() }
        }
    })
}

fn consent_path(capability: Capability, child: Option<&str>) -> Result<String, String> {
    let name = capability.consent_name().ok_or("That permission is not available.")?;
    Ok(match child {
        Some(child) => format!(r"{CONSENT}\{name}\{child}"),
        None => format!(r"{CONSENT}\{name}"),
    })
}

fn current_value(target: &BackupTarget) -> Result<String, String> {
    match target {
        BackupTarget::Consent { path } => read_raw_consent(path).ok_or_else(|| "That permission is no longer listed.".into()),
        BackupTarget::ConsentMany { paths } => {
            let first = paths.first().ok_or("That desktop app is no longer listed.")?;
            Ok(read_raw_consent(first).unwrap_or_else(|| "Allow".into()))
        }
        BackupTarget::NotifyGlobal => {
            let on = hkcu()
                .open_subkey_with_flags(PUSH, KEY_READ)
                .ok()
                .and_then(|k| k.get_value::<u32, _>("ToastEnabled").ok())
                .unwrap_or(1);
            Ok(on.to_string())
        }
        BackupTarget::NotifyApp { id } => {
            let on = hkcu()
                .open_subkey_with_flags(format!(r"{NOTIFY}\{id}"), KEY_READ)
                .ok()
                .and_then(|k| k.get_value::<u32, _>("Enabled").ok())
                .unwrap_or(1);
            Ok(on.to_string())
        }
    }
}

fn write_value(target: &BackupTarget, value: &str) -> Result<(), String> {
    match target {
        BackupTarget::Consent { path } => write_consent(path, value),
        BackupTarget::ConsentMany { paths } => {
            for path in paths {
                write_consent(path, value)?;
            }
            Ok(())
        }
        BackupTarget::NotifyGlobal => write_dword(PUSH, "ToastEnabled", value),
        BackupTarget::NotifyApp { id } => write_dword(&format!(r"{NOTIFY}\{id}"), "Enabled", value),
    }
}

fn write_consent(path: &str, value: &str) -> Result<(), String> {
    if !matches!(value, "Allow" | "Deny" | "Prompt") {
        return Err("That permission value is not allowed.".into());
    }
    let key = hkcu()
        .open_subkey_with_flags(path, KEY_WRITE)
        .map_err(|_| "Windows would not let DiskWise change this permission.".to_string())?;
    key.set_value("Value", &value.to_string()).map_err(|e| e.to_string())
}

fn write_dword(path: &str, name: &str, value: &str) -> Result<(), String> {
    let number: u32 = value.parse().map_err(|_| "That notification value is not allowed.".to_string())?;
    if number > 1 {
        return Err("That notification value is not allowed.".into());
    }
    let key = hkcu()
        .open_subkey_with_flags(path, KEY_WRITE)
        .map_err(|_| "Windows would not let DiskWise change this notification setting.".to_string())?;
    key.set_value(name, &number).map_err(|e| e.to_string())
}

fn record(item: &PermissionItem, want: Access, backup: String) -> Result<(), String> {
    let action = match want {
        Access::Allow => Action::PermissionAllow,
        Access::Deny => Action::PermissionDeny,
        Access::Prompt => Action::PermissionAsk,
    };
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: format!("{} · {}", item.capability.label(), item.name),
        action,
        from: item.detail.clone().into(),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::Permission { backup }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

fn read_consent(path: &str) -> Option<Access> {
    read_raw_consent(path).map(|v| Access::from_text(&v))
}

fn read_raw_consent(path: &str) -> Option<String> {
    hkcu().open_subkey_with_flags(path, KEY_READ).ok()?.get_value("Value").ok()
}

fn machine_denied(consent: &str) -> bool {
    RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{consent}"), KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("Value").ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("Deny"))
}

fn hkcu() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

pub fn decode_nonpackaged(key: &str) -> Option<PathBuf> {
    if key.is_empty() || key.contains("..") || key.contains('\0') {
        return None;
    }
    let path = PathBuf::from(key.replace('#', "\\"));
    if path.as_os_str().is_empty() {
        return None;
    }
    Some(path)
}

fn pretty_family(family: &str) -> String {
    family.split('_').next().unwrap_or(family).to_string()
}

fn notify_name(id: &str, names: &HashMap<String, String>) -> String {
    if let Some((family, _)) = id.split_once('!') {
        return names.get(family).cloned().unwrap_or_else(|| pretty_family(family));
    }
    id.to_string()
}

fn packaged_names() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(root) = hkcu().open_subkey_with_flags(APPX, KEY_READ) else { return out };
    for full in root.enum_keys().flatten() {
        let Some(family) = family_from_full(&full) else { continue };
        let Ok(key) = root.open_subkey_with_flags(&full, KEY_READ) else { continue };
        let display = key.get_value::<String, _>("DisplayName").unwrap_or_default();
        let name = resolve_display(&full, &display).unwrap_or_else(|| pretty_family(&family));
        out.entry(family).or_insert(name);
    }
    out
}

fn family_from_full(full: &str) -> Option<String> {
    let publisher = full.rsplit('_').next()?;
    let name = full.split('_').next()?;
    if name.is_empty() || publisher.is_empty() {
        return None;
    }
    Some(format!("{name}_{publisher}"))
}

fn resolve_display(full: &str, display: &str) -> Option<String> {
    if display.is_empty() {
        return None;
    }
    if !display.starts_with("ms-resource:") {
        return Some(display.to_string());
    }
    let source = format!("@{{{full}?{display}}}");
    let wide_src = wide(&source);
    let mut buf = vec![0u16; 512];
    let hr = unsafe { SHLoadIndirectString(wide_src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut()) };
    if hr != 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buf).trim_end_matches('\0').trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use winreg::enums::KEY_WRITE;

    #[test]
    fn nonpackaged_key_becomes_a_windows_path() {
        let path = decode_nonpackaged(r"C:#Program Files#BraveSoftware#Brave-Browser#Application#brave.exe").unwrap();
        assert_eq!(path, PathBuf::from(r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"));
        assert!(decode_nonpackaged(r"C:#Windows#..#System32#cmd.exe").is_none());
        assert!(decode_nonpackaged("").is_none());
    }

    #[test]
    fn package_family_comes_from_the_full_name() {
        assert_eq!(
            family_from_full("Microsoft.WindowsCamera_2026.2610.4.0_x64__8wekyb3d8bbwe").as_deref(),
            Some("Microsoft.WindowsCamera_8wekyb3d8bbwe")
        );
    }

    #[test]
    fn camera_master_switch_is_listed() {
        let items = list();
        assert!(items.iter().any(|i| i.id == "camera:global"));
        assert!(items.iter().any(|i| i.capability == Capability::Notifications && i.id == "notifications:global"));
    }

    #[test]
    fn permission_change_can_be_restored() {
        let key_name = r"C:#Users#diskwise-permission-test.exe";
        let path = format!(r"{CONSENT}\webcam\NonPackaged\{key_name}");
        let parent = hkcu()
            .open_subkey_with_flags(format!(r"{CONSENT}\webcam\NonPackaged"), KEY_READ | KEY_WRITE)
            .expect("webcam NonPackaged");
        let (key, _) = parent.create_subkey(&key_name).expect("test key");
        key.set_value("Value", &"Allow".to_string()).unwrap();
        drop(key);

        let item = PermissionItem {
            id: "camera:exe:diskwise-permission-test.exe".into(),
            capability: Capability::Camera,
            name: "diskwise-permission-test.exe".into(),
            detail: r"C:\Users\diskwise-permission-test.exe".into(),
            access: Access::Allow,
            target: Target::Desktop { capability: Capability::Camera, keys: vec![key_name.into()] },
            locked: false,
            lock_reason: String::new(),
        };
        set_access(&item, Access::Deny, false).expect("deny");
        let denied = hkcu().open_subkey(&path).unwrap().get_value::<String, _>("Value").unwrap();
        assert_eq!(denied, "Deny");
        let entries = history::load().unwrap();
        let backup = entries
            .iter()
            .rev()
            .find(|e| e.title.contains("diskwise-permission-test.exe"))
            .and_then(|e| e.changes.first())
            .and_then(|c| match c {
                Change::Permission { backup } => Some(backup.clone()),
                _ => None,
            })
            .expect("history backup");
        restore_backup(&backup).expect("restore");
        let restored = hkcu().open_subkey(&path).unwrap().get_value::<String, _>("Value").unwrap();
        assert_eq!(restored, "Allow");
        let mut asked = item.clone();
        asked.access = Access::Allow;
        set_access(&asked, Access::Prompt, false).expect("ask");
        let prompt = hkcu().open_subkey(&path).unwrap().get_value::<String, _>("Value").unwrap();
        assert_eq!(prompt, "Prompt");
        let entries = history::load().unwrap();
        let backup = entries
            .iter()
            .rev()
            .find(|e| e.title.contains("diskwise-permission-test.exe") && e.action == Action::PermissionAsk)
            .and_then(|e| e.changes.first())
            .and_then(|c| match c {
                Change::Permission { backup } => Some(backup.clone()),
                _ => None,
            })
            .expect("ask backup");
        restore_backup(&backup).expect("restore ask");
        let restored = hkcu().open_subkey(&path).unwrap().get_value::<String, _>("Value").unwrap();
        assert_eq!(restored, "Allow");
        let _ = parent.delete_subkey_all(&key_name);
        if let Ok(mut all) = history::load() {
            all.retain(|e| !e.title.contains("diskwise-permission-test.exe"));
            let _ = fs::write(crate::brand::data_dir().join("history.json"), serde_json::to_vec_pretty(&all).unwrap());
        }
    }

    #[test]
    fn locked_permission_is_not_changed() {
        let item = PermissionItem {
            id: "location:global".into(),
            capability: Capability::Location,
            name: "Location access".into(),
            detail: "Master switch".into(),
            access: Access::Allow,
            target: Target::Global { capability: Capability::Location },
            locked: true,
            lock_reason: "Windows has turned this off for this PC.".into(),
        };
        assert!(set_access(&item, Access::Deny, false).is_err());
    }

    #[test]
    fn notifications_cannot_be_set_to_ask() {
        let item = PermissionItem {
            id: "notifications:global".into(),
            capability: Capability::Notifications,
            name: "Notifications".into(),
            detail: "Master switch".into(),
            access: Access::Allow,
            target: Target::NotifyGlobal,
            locked: false,
            lock_reason: String::new(),
        };
        assert!(set_access(&item, Access::Prompt, true).is_err());
    }

    #[test]
    fn board_puts_one_app_on_one_row() {
        let items = vec![
            PermissionItem {
                id: "camera:pkg:WhatsApp_family".into(),
                capability: Capability::Camera,
                name: "WhatsApp".into(),
                detail: "WhatsApp_family".into(),
                access: Access::Prompt,
                target: Target::Packaged { capability: Capability::Camera, family: "WhatsApp_family".into() },
                locked: false,
                lock_reason: String::new(),
            },
            PermissionItem {
                id: "microphone:pkg:WhatsApp_family".into(),
                capability: Capability::Microphone,
                name: "WhatsApp".into(),
                detail: "WhatsApp_family".into(),
                access: Access::Prompt,
                target: Target::Packaged { capability: Capability::Microphone, family: "WhatsApp_family".into() },
                locked: false,
                lock_reason: String::new(),
            },
            PermissionItem {
                id: "notifications:app:WhatsApp_family!App".into(),
                capability: Capability::Notifications,
                name: "WhatsApp".into(),
                detail: "WhatsApp_family!App".into(),
                access: Access::Allow,
                target: Target::NotifyApp { id: "WhatsApp_family!App".into() },
                locked: false,
                lock_reason: String::new(),
            },
            PermissionItem {
                id: "camera:exe:brave.exe".into(),
                capability: Capability::Camera,
                name: "brave.exe".into(),
                detail: r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe".into(),
                access: Access::Allow,
                target: Target::Desktop { capability: Capability::Camera, keys: vec!["brave".into()] },
                locked: false,
                lock_reason: String::new(),
            },
            PermissionItem {
                id: "notifications:app:Brave".into(),
                capability: Capability::Notifications,
                name: "Brave".into(),
                detail: "Brave".into(),
                access: Access::Allow,
                target: Target::NotifyApp { id: "Brave".into() },
                locked: false,
                lock_reason: String::new(),
            },
        ];
        let board = board(&items);
        let whatsapp = board.apps.iter().find(|row| row.name == "WhatsApp").expect("WhatsApp");
        assert!(whatsapp.slots[0].is_some());
        assert!(whatsapp.slots[1].is_some());
        assert!(whatsapp.slots[3].is_some());
        let brave = board.apps.iter().find(|row| row.name == "brave.exe").expect("brave");
        assert!(brave.slots[0].is_some());
        assert!(brave.slots[3].is_some());
        assert_eq!(board.apps.iter().filter(|row| row.name == "WhatsApp" || row.name == "brave.exe").count(), 2);
    }
}
