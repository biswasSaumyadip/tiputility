//! List saved Wi-Fi networks and USB history. Forget or remove only after a backup where possible.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action};
use crate::retarget::Change;
use crate::winutil::{is_admin, now_string};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const USB: &str = r"SYSTEM\CurrentControlSet\Enum\USB";
const USBSTOR: &str = r"SYSTEM\CurrentControlSet\Enum\USBSTOR";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Wifi,
    Usb,
}

#[derive(Clone, Debug)]
pub struct DeviceItem {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub detail: String,
    pub value: String,
    pub connected: bool,
    pub locked: bool,
    pub lock_reason: String,
    pub target: String,
}

#[derive(Default)]
pub struct DeviceState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<DeviceItem>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    kind: String,
    name: String,
    profile: String,
}

pub fn run_list(state: Arc<Mutex<DeviceState>>, generation: u64) {
    lock(&state).stage = "Reading Wi-Fi and USB history".into();
    let items = list();
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(items);
        slot.running = false;
        slot.stage.clear();
    }
}

pub fn list() -> Vec<DeviceItem> {
    let mut items = wifi_items();
    items.extend(usb_items());
    items
}

pub fn forget(item: &DeviceItem, dry_run: bool) -> Result<(), String> {
    if item.locked {
        return Err(if item.lock_reason.is_empty() {
            "This device stays protected.".into()
        } else {
            item.lock_reason.clone()
        });
    }
    match item.kind {
        Kind::Wifi => forget_wifi(item, dry_run),
        Kind::Usb => remove_usb(item, dry_run),
    }
}

pub fn restore_backup(text: &str) -> Result<(), String> {
    let backup: Backup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if backup.kind != "wifi" {
        return Err("Plug the device in again. DiskWise cannot put this USB record back.".into());
    }
    if !safe_wifi_name(&backup.name) {
        return Err("That Wi-Fi name is not allowed.".into());
    }
    if wifi_names().iter().any(|name| name == &backup.name) {
        return Err("That Wi-Fi network is already saved.".into());
    }
    let path = PathBuf::from(&backup.profile);
    if !path.is_file() {
        return Err("The Wi-Fi backup is missing.".into());
    }
    let folder = path.to_string_lossy();
    let out = run("netsh", &["wlan", "add", "profile", &format!("filename=\"{folder}\""), "user=all"])?;
    if wifi_names().iter().any(|name| name == &backup.name) {
        Ok(())
    } else {
        Err(if out.trim().is_empty() {
            "Windows would not restore that Wi-Fi network.".into()
        } else {
            out.trim().to_string()
        })
    }
}

fn wifi_items() -> Vec<DeviceItem> {
    let connected = current_wifi_names();
    let mut items: Vec<DeviceItem> = wifi_names()
        .into_iter()
        .map(|name| {
            let on = connected.iter().any(|current| wifi_connected(&name, current));
            let auth = wifi_auth(&name);
            let mut detail = match auth {
                Some(auth) => format!("Saved Wi-Fi network · {auth}. The password stays hidden."),
                None => "Saved Wi-Fi network. The password stays hidden.".into(),
            };
            if on {
                detail.push_str(" This PC is using it now.");
            }
            DeviceItem {
                id: format!("wifi:{name}"),
                kind: Kind::Wifi,
                name: name.clone(),
                detail,
                value: if on { "Connected".into() } else { "Saved".into() },
                connected: on,
                locked: false,
                lock_reason: String::new(),
                target: name,
            }
        })
        .collect();
    items.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    items
}

fn usb_items() -> Vec<DeviceItem> {
    let connected = connected_usb_ids();
    let storage = usbstor_names();
    let children = usb_child_names();
    let admin = is_admin();
    let mut items = Vec::new();
    let Ok(root) = hklm().open_subkey_with_flags(USB, KEY_READ) else {
        return items;
    };
    for key_name in root.enum_keys().flatten() {
        if skip_usb_key(&key_name) {
            continue;
        }
        let Ok(key) = root.open_subkey_with_flags(&key_name, KEY_READ) else {
            continue;
        };
        for instance in key.enum_keys().flatten() {
            let target = format!(r"USB\{key_name}\{instance}");
            let Ok(node) = key.open_subkey_with_flags(&instance, KEY_READ) else {
                continue;
            };
            let desc = decode_desc(&reg_string(&node, "DeviceDesc").unwrap_or_default());
            if skip_usb_desc(&desc) {
                continue;
            }
            let friendly = reg_string(&node, "FriendlyName").unwrap_or_default();
            let serial = instance.split('&').next().unwrap_or(&instance).to_string();
            let name = usb_display_name(&key_name, &friendly, &desc, storage.get(&serial), children.get(&vid_pid(&key_name)));
            let on = connected.contains(&target.to_lowercase());
            let (locked, lock_reason) = usb_lock(on, admin);
            let value = if on { "Connected" } else { "Not connected" };
            items.push(DeviceItem {
                id: format!("usb:{target}"),
                kind: Kind::Usb,
                name,
                detail: target.clone(),
                value: value.into(),
                connected: on,
                locked,
                lock_reason,
                target,
            });
        }
    }
    items.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    items
}

fn forget_wifi(item: &DeviceItem, dry_run: bool) -> Result<(), String> {
    if !safe_wifi_name(&item.target) {
        return Err("That Wi-Fi name is not allowed.".into());
    }
    if !wifi_names().iter().any(|name| name == &item.target) {
        return Err("That Wi-Fi network is no longer saved.".into());
    }
    if dry_run {
        return Ok(());
    }
    let profile = export_wifi(&item.target)?;
    let out = run("netsh", &["wlan", "delete", "profile", &format!("name=\"{}\"", item.target)])?;
    if wifi_names().iter().any(|name| name == &item.target) {
        return Err(if out.trim().is_empty() {
            "Windows would not forget that Wi-Fi network.".into()
        } else {
            out.trim().to_string()
        });
    }
    let backup = serde_json::to_string(&Backup {
        kind: "wifi".into(),
        name: item.target.clone(),
        profile: profile.to_string_lossy().into_owned(),
    })
    .map_err(|e| e.to_string())?;
    record(item, Action::DeviceForget, backup)
}

fn remove_usb(item: &DeviceItem, dry_run: bool) -> Result<(), String> {
    if !safe_instance(&item.target) {
        return Err("That USB device is not allowed.".into());
    }
    if !is_admin() {
        return Err("Removing USB history needs administrator rights.".into());
    }
    if connected_usb_ids().contains(&item.target.to_lowercase()) {
        return Err("This device is plugged in.".into());
    }
    if dry_run {
        return Ok(());
    }
    let out = run("pnputil", &["/remove-device", &item.target])?;
    if usb_still_listed(&item.target) {
        return Err(if out.trim().is_empty() {
            "Windows would not remove that USB device.".into()
        } else {
            out.trim().to_string()
        });
    }
    record(item, Action::DeviceRemove, String::new())
}

fn record(item: &DeviceItem, action: Action, backup: String) -> Result<(), String> {
    let changes = if backup.is_empty() {
        Vec::new()
    } else {
        vec![Change::Device { backup }]
    };
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: item.name.clone(),
        action,
        from: item.target.clone().into(),
        to: None,
        size: 0,
        linked: false,
        changes,
        status: Status::Done,
    };
    history::put(&mut entry)
}

fn export_wifi(name: &str) -> Result<PathBuf, String> {
    let dir = crate::brand::data_dir().join("wifi-backups");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = now_string().replace([':', ' '], "-");
    let folder = dir.join(format!("{stamp}-{}", safe_file(name)));
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let folder_text = folder.to_string_lossy();
    run("netsh", &["wlan", "export", "profile", &format!("name=\"{name}\""), &format!("folder=\"{folder_text}\"")])?;
    let exported = fs::read_dir(&folder)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("xml"))
        .ok_or_else(|| "Windows did not export that Wi-Fi network.".to_string())?;
    let dest = dir.join(format!("{}.xml", safe_file(name)));
    fs::copy(&exported, &dest).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&folder);
    Ok(dest)
}

fn wifi_names() -> Vec<String> {
    run("netsh", &["wlan", "show", "profiles"])
        .map(|text| profile_names(&text))
        .unwrap_or_default()
}

fn profile_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some((left, name)) = line.split_once(" : ") else {
            continue;
        };
        if left.to_lowercase().contains("profile") && safe_wifi_name(name) && !names.iter().any(|seen| seen == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn current_wifi_names() -> Vec<String> {
    run(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "Get-NetConnectionProfile | ForEach-Object { $_.Name }",
        ],
    )
    .map(|text| {
        text.lines()
            .map(|line| line.trim_end_matches('\r').trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

fn wifi_connected(profile: &str, current: &str) -> bool {
    current == profile
        || current
            .strip_prefix(profile)
            .is_some_and(|rest| rest.starts_with(' ') && rest[1..].chars().all(|c| c.is_ascii_digit()))
}

fn wifi_auth(name: &str) -> Option<String> {
    let root = crate::winutil::program_data().join(r"Microsoft\Wlansvc\Profiles\Interfaces");
    for iface in fs::read_dir(root).ok()?.flatten() {
        for file in fs::read_dir(iface.path()).ok()?.flatten() {
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("xml") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if xml_tag(&text, "name").as_deref() == Some(name) {
                return xml_tag(&text, "authentication");
            }
        }
    }
    None
}

fn xml_tag(text: &str, tag: &str) -> Option<String> {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    let from = text.find(&start)? + start.len();
    let to = text[from..].find(&end)? + from;
    let value = text[from..to].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn connected_usb_ids() -> HashSet<String> {
    let Ok(text) = run("pnputil", &["/enum-devices", "/connected"]) else {
        return HashSet::new();
    };
    text.lines()
        .filter_map(|line| line.split_once(':').map(|(_, id)| id.trim().to_lowercase()))
        .filter(|id| id.starts_with(r"usb\") || id.starts_with(r"usbstor\"))
        .collect()
}

fn usbstor_names() -> HashMap<String, String> {
    let mut names = HashMap::new();
    let Ok(root) = hklm().open_subkey_with_flags(USBSTOR, KEY_READ) else {
        return names;
    };
    for class in root.enum_keys().flatten() {
        let Ok(key) = root.open_subkey_with_flags(&class, KEY_READ) else {
            continue;
        };
        for instance in key.enum_keys().flatten() {
            let Ok(node) = key.open_subkey_with_flags(&instance, KEY_READ) else {
                continue;
            };
            let serial = instance.split('&').next().unwrap_or(&instance).to_string();
            if let Some(name) = reg_string(&node, "FriendlyName").filter(|name| !name.is_empty()) {
                names.insert(serial, name);
            }
        }
    }
    names
}

fn usb_child_names() -> HashMap<String, String> {
    let mut names = HashMap::new();
    let Ok(root) = hklm().open_subkey_with_flags(USB, KEY_READ) else {
        return names;
    };
    for key_name in root.enum_keys().flatten() {
        if !key_name.to_uppercase().contains("&MI_") {
            continue;
        }
        let parent = vid_pid(&key_name);
        let Ok(key) = root.open_subkey_with_flags(&key_name, KEY_READ) else {
            continue;
        };
        for instance in key.enum_keys().flatten() {
            let Ok(node) = key.open_subkey_with_flags(&instance, KEY_READ) else {
                continue;
            };
            let friendly = reg_string(&node, "FriendlyName").unwrap_or_default();
            let desc = decode_desc(&reg_string(&node, "DeviceDesc").unwrap_or_default());
            let candidate = if !friendly.is_empty() { friendly } else { desc };
            if candidate.is_empty() || generic_usb_name(&candidate) {
                continue;
            }
            names.entry(parent.clone()).or_insert(candidate);
        }
    }
    names
}

fn usb_display_name(
    key_name: &str,
    friendly: &str,
    desc: &str,
    storage: Option<&String>,
    child: Option<&String>,
) -> String {
    if !friendly.is_empty() {
        return friendly.to_string();
    }
    if let Some(name) = storage {
        return name.clone();
    }
    if let Some(name) = child {
        return name.clone();
    }
    if !desc.is_empty() && !generic_usb_name(desc) {
        return desc.to_string();
    }
    if !desc.is_empty() {
        return format!("{desc} ({})", vid_pid(key_name));
    }
    vid_pid(key_name)
}

fn usb_lock(connected: bool, admin: bool) -> (bool, String) {
    if connected {
        return (true, "This device is plugged in.".into());
    }
    if !admin {
        return (true, "Removing USB history needs administrator rights.".into());
    }
    (false, String::new())
}

fn skip_usb_key(key_name: &str) -> bool {
    let upper = key_name.to_uppercase();
    upper.starts_with("ROOT_HUB") || (upper.starts_with("VID_") && upper.matches('&').count() != 1)
}

fn skip_usb_desc(desc: &str) -> bool {
    let lower = desc.to_lowercase();
    lower.contains("hub") || lower.contains("host controller") || lower.contains("bluetooth")
}

fn generic_usb_name(name: &str) -> bool {
    matches!(
        name,
        "USB Composite Device"
            | "USB Input Device"
            | "USB Mass Storage Device"
            | "USB Audio Device"
            | "USB Video Device"
            | "ADB Interface"
            | "HID-compliant device"
    )
}

fn vid_pid(key_name: &str) -> String {
    key_name.split("&MI_").next().unwrap_or(key_name).to_string()
}

fn decode_desc(desc: &str) -> String {
    desc.rsplit_once(';').map(|(_, name)| name.trim().to_string()).unwrap_or_else(|| desc.trim().to_string())
}

fn usb_still_listed(target: &str) -> bool {
    let Some((bus, rest)) = target.split_once('\\') else {
        return false;
    };
    let Some((key_name, instance)) = rest.split_once('\\') else {
        return false;
    };
    let path = format!(r"SYSTEM\CurrentControlSet\Enum\{bus}\{key_name}\{instance}");
    hklm().open_subkey_with_flags(path, KEY_READ).is_ok()
}

fn safe_wifi_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains(['*', '?', '"', '\n', '\r', '\0'])
}

fn safe_instance(id: &str) -> bool {
    let upper = id.to_uppercase();
    (upper.starts_with(r"USB\") || upper.starts_with(r"USBSTOR\"))
        && id.matches('\\').count() == 2
        && !id.contains(['*', '?', '/', '"', '\n', '\r', '\0'])
}

fn safe_file(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if safe.is_empty() {
        "wifi".into()
    } else {
        safe
    }
}

fn reg_string(key: &RegKey, name: &str) -> Option<String> {
    key.get_value::<String, _>(name).ok().filter(|value| !value.is_empty())
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not start {program}: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&out.stderr).into_owned();
    }
    if !out.status.success() && text.trim().is_empty() {
        return Err(format!("{program} failed."));
    }
    Ok(text)
}

fn hklm() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_names_keep_spaces_and_reject_wildcards() {
        let text = "\
    All User Profile     : Silverhand's Relic\r\n\
    All User Profile     : STR PG RECPSTION \r\n\
    All User Profile     : bad*name\r\n";
        let names = profile_names(text);
        assert_eq!(names, vec!["Silverhand's Relic".to_string(), "STR PG RECPSTION ".to_string()]);
        assert!(!safe_wifi_name("bad*name"));
        assert!(!safe_instance(r"USB\VID_0781&PID_5567\*"));
        assert!(safe_instance(r"USB\VID_0781&PID_5567\03007513090622162115"));
        assert!(skip_usb_key("VID_04E8&PID_6860&ADB"));
        assert!(skip_usb_key("VID_041E&PID_3272&MI_00"));
        assert!(!skip_usb_key("VID_0781&PID_5567"));
    }

    #[test]
    fn connection_name_can_have_a_windows_suffix() {
        assert!(wifi_connected("ACT-ai_102795517393", "ACT-ai_102795517393 2"));
        assert!(!wifi_connected("ACT-ai", "ACT-ai_102795517393"));
    }

    #[test]
    fn lists_saved_wifi_and_usb_history() {
        let items = list();
        assert!(items.iter().any(|item| item.kind == Kind::Wifi));
        assert!(items.iter().any(|item| item.name.contains("SanDisk") || item.target.to_uppercase().contains("VID_0781")));
        assert!(items.iter().all(|item| item.kind != Kind::Wifi || !item.name.contains("WFD_GROUP")));
    }

    #[test]
    fn usb_history_stays_locked_without_admin_or_while_plugged_in() {
        let items = list();
        for item in items.iter().filter(|item| item.kind == Kind::Usb) {
            if item.connected || !is_admin() {
                assert!(item.locked, "{} should stay locked", item.name);
                assert!(forget(item, true).is_err());
            }
        }
    }

    #[test]
    fn wifi_forget_dry_run_leaves_the_network_saved() {
        let Some(item) = list().into_iter().find(|item| item.kind == Kind::Wifi && !item.connected) else {
            return;
        };
        forget(&item, true).expect("dry run");
        assert!(wifi_names().iter().any(|name| name == &item.target));
    }
}
