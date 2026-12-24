//! Point apps at a folder's new home, recording every change so it can be undone.

use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use serde::{Deserialize, Serialize};
use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, SHSetKnownFolderPath};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};
use winreg::enums::{
    RegType, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
};
use winreg::types::FromRegValue;
use winreg::{RegKey, RegValue};

use crate::model::Suggestion;
use crate::winutil::{is_under, roaming_appdata, user_profile, wide};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Change {
    /// A user environment variable was set. `old` holds the text and whether it was expandable.
    EnvSet { name: String, old: Option<(String, bool)>, new: String },
    /// Paths inside an existing variable were rewritten.
    EnvRewrite { machine: bool, name: String, from: String, to: String },
    KnownFolder { which: String, old: PathBuf, new: PathBuf },
    File { path: PathBuf, old: Option<String>, new: String },
    /// JSON backup of a disabled startup item.
    Startup { backup: String },
    /// Previous start type of a service DiskWise disabled.
    Service { name: String, start: u32 },
    /// JSON backup of one Uninstall listing DiskWise removed.
    UninstallKey { backup: String },
    /// JSON backup of one app permission DiskWise changed.
    Permission { backup: String },
    /// JSON backup of one advertising ID or diagnostic privacy switch.
    Telemetry { backup: String },
    /// JSON backup of one saved Wi-Fi network.
    Device { backup: String },
    /// JSON backup of one Windows optional feature.
    Feature { backup: String },
}

// ---- Environment -------------------------------------------------------------------------

fn env_key(machine: bool, access: u32) -> std::io::Result<RegKey> {
    if machine {
        RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            access,
        )
    } else {
        RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", access)
    }
}

/// Keeps the registry type. PATH must stay expandable or %SystemRoot% entries stop working.
fn reg_text(text: &str, vtype: RegType) -> RegValue {
    let bytes = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    RegValue { bytes, vtype }
}

fn expand(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else { break };
        let name = &rest[start + 1..start + 1 + len];
        out.push_str(&rest[..start]);
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => out.push_str(&v),
            _ => out.push_str(&rest[start..start + len + 2]),
        }
        rest = &rest[start + len + 2..];
    }
    out + rest
}

/// Rewrite the entries of a `;` list that sit inside `from`. None if nothing matches.
fn rewrite_list(value: &str, from: &str, to: &str) -> Option<String> {
    let from_l = from.trim_end_matches('\\').to_lowercase();
    let mut changed = false;
    let parts: Vec<String> = value
        .split(';')
        .map(|part| {
            let full = expand(part);
            if is_under(full.trim_end_matches('\\').to_lowercase().as_str(), &from_l) {
                changed = true;
                format!("{}{}", to.trim_end_matches('\\'), full.get(from_l.len()..).unwrap_or(""))
            } else {
                part.to_string()
            }
        })
        .collect();
    changed.then(|| parts.join(";"))
}

fn rewrite_env(
    from: &Path,
    to: &Path,
    old_path_still_works: bool,
    changes: &mut Vec<Change>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let (from, to) = (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned());
    for machine in [false, true] {
        let Ok(key) = env_key(machine, KEY_READ) else { continue };
        let hits: Vec<_> = key
            .enum_values()
            .flatten()
            .filter(|(_, v)| v.vtype == REG_SZ || v.vtype == REG_EXPAND_SZ)
            .filter_map(|(name, v)| {
                let text = String::from_reg_value(&v).ok()?;
                Some((name, rewrite_list(&text, &from, &to)?, v.vtype))
            })
            .collect();
        for (name, text, vtype) in hits {
            let written = env_key(machine, KEY_SET_VALUE)
                .and_then(|k| k.set_raw_value(&name, &reg_text(&text, vtype)));
            match written {
                Ok(()) => changes.push(Change::EnvRewrite {
                    machine,
                    name,
                    from: from.clone(),
                    to: to.clone(),
                }),
                Err(_) if old_path_still_works => warnings.push(format!(
                    "System variable {name} still uses the old path. It works through the link."
                )),
                Err(e) => {
                    return Err(format!(
                        "System variable {name} uses this folder and could not be updated ({e}). \
                         Restart DiskWise as administrator and try again."
                    ))
                }
            }
        }
    }
    Ok(())
}

fn read_user_env(name: &str) -> Option<(String, bool)> {
    let v = env_key(false, KEY_READ).ok()?.get_raw_value(name).ok()?;
    Some((String::from_reg_value(&v).ok()?, v.vtype == REG_EXPAND_SZ))
}

fn set_env(name: &str, value: &Path, changes: &mut Vec<Change>) -> Result<(), String> {
    let new = value.to_string_lossy().into_owned();
    let old = read_user_env(name);
    if old.as_ref().is_some_and(|(v, _)| v.eq_ignore_ascii_case(&new)) {
        return Ok(());
    }
    env_key(false, KEY_SET_VALUE)
        .and_then(|k| k.set_raw_value(name, &reg_text(&new, REG_SZ)))
        .map_err(|e| format!("Could not set {name}: {e}"))?;
    changes.push(Change::EnvSet { name: name.into(), old, new });
    Ok(())
}

fn broadcast() {
    let env = wide("Environment");
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            &mut result,
        );
    }
}

// ---- Windows folders and config files ----------------------------------------------------

fn folder_id(which: &str) -> Option<GUID> {
    Some(match which {
        "downloads" => GUID::from_u128(0x374DE290_123F_4565_9164_39C4925E467B),
        "videos" => GUID::from_u128(0x18989B1D_99B5_455B_841C_AB7C74E4DDFC),
        "documents" => GUID::from_u128(0xFDD39AD0_238F_46AF_ADB4_6C85480369C7),
        "pictures" => GUID::from_u128(0x33E28130_4E1E_4676_835A_98395C3BC3BB),
        "desktop" => GUID::from_u128(0xB4BFCC3A_DB2C_424C_B029_7FE99A87C641),
        _ => return None,
    })
}

pub fn known_folder(which: &str) -> Option<PathBuf> {
    let id = folder_id(which)?;
    unsafe {
        let mut raw = null_mut();
        let hr = SHGetKnownFolderPath(&id, 0, null_mut(), &mut raw);
        let path = (hr == 0).then(|| {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(raw, len)))
        });
        CoTaskMemFree(raw as *const _);
        path
    }
}

fn set_known_folder(which: &str, path: &Path) -> Result<(), String> {
    let id = folder_id(which).ok_or("Unknown Windows folder")?;
    let hr = unsafe { SHSetKnownFolderPath(&id, 0, null_mut(), wide(path).as_ptr()) };
    if hr == 0 {
        Ok(())
    } else {
        Err(format!("Windows would not redirect the {which} folder (0x{hr:08X})."))
    }
}

fn write_scoop_config(root: &Path, changes: &mut Vec<Change>) -> Result<(), String> {
    let path = user_profile().join(r".config\scoop\config.json");
    let mut value: serde_json::Value = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({})),
        Err(_) => serde_json::json!({}),
    };
    if !value.is_object() {
        value = serde_json::json!({});
    }
    value["root_path"] = serde_json::Value::String(root.to_string_lossy().into_owned());
    value["cache_path"] = serde_json::Value::String(root.join("cache").to_string_lossy().into_owned());
    let new = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    write_file(path, new, changes)
}

fn write_file(path: PathBuf, new: String, changes: &mut Vec<Change>) -> Result<(), String> {
    let old = match fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
    };
    fs::write(&path, &new).map_err(|e| format!("Could not update {}: {e}", path.display()))?;
    changes.push(Change::File { path, old, new });
    Ok(())
}

/// Add the repository location, keeping any mirrors and logins already in settings.xml.
fn maven_settings(existing: Option<&str>, repo: &str) -> Result<String, String> {
    let line = format!("\n  <localRepository>{repo}</localRepository>");
    let Some(text) = existing else {
        return Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <settings xmlns=\"http://maven.apache.org/SETTINGS/1.2.0\">{line}\n</settings>\n"
        ));
    };
    let mut visible = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        visible.push_str(&rest[..start]);
        rest = rest[start..].find("-->").map_or("", |end| &rest[start + end + 3..]);
    }
    visible.push_str(rest);
    if visible.contains("<localRepository>") {
        return Err("Maven's settings.xml already sets a repository location. Change it there.".into());
    }
    let open = text.find("<settings").and_then(|s| text[s..].find('>').map(|e| s + e + 1));
    let at = open.ok_or("Maven's settings.xml could not be understood.")?;
    Ok(format!("{}{line}{}", &text[..at], &text[at..]))
}

// ---- Public API --------------------------------------------------------------------------

/// Whether apps can be told about the new location automatically.
pub fn can_redirect(id: &str) -> bool {
    id.starts_with("jb:")
        || matches!(
            id,
            "downloads" | "videos" | "documents" | "pictures" | "desktop" | "scoop" | "gradle_home" | "gradle_c" | "nuget_packages" | "m2"
                | "cargo" | "rustup" | "conda" | "ollama" | "android_sdk" | "android_home"
                | "vscode_ext" | "ruby" | "msys64" | "mingw"
        )
}

pub fn cache_variable(id: &str) -> Option<&'static str> {
    Some(match id {
        "user_temp" => "TEMP",
        "pip_cache" => "PIP_CACHE_DIR",
        "npm_cache" => "npm_config_cache",
        "yarn_cache" => "YARN_CACHE_FOLDER",
        "go_build" => "GOCACHE",
        "nuget_http" => "NUGET_HTTP_CACHE_PATH",
        _ => return None,
    })
}

/// Apply redirects for a moved folder. On error, everything already changed is put back.
pub fn redirect(
    item: &Suggestion,
    new: &Path,
    link: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<Change>, String> {
    let mut changes = Vec::new();
    let result = redirect_inner(item, new, link, &mut changes, warnings);
    if let Err(e) = result {
        warnings.extend(revert(&changes));
        return Err(e);
    }
    broadcast();
    Ok(changes)
}

fn redirect_inner(
    item: &Suggestion,
    new: &Path,
    link: bool,
    changes: &mut Vec<Change>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    rewrite_env(&item.path, new, link, changes, warnings)?;
    match item.id.as_str() {
        which @ ("downloads" | "videos" | "documents" | "pictures" | "desktop") => {
            set_known_folder(which, new)?;
            changes.push(Change::KnownFolder {
                which: which.into(),
                old: item.path.clone(),
                new: new.into(),
            });
        }
        "scoop" => {
            set_env("SCOOP", new, changes)?;
            write_scoop_config(new, changes)?;
        }
        "gradle_home" => set_env("GRADLE_USER_HOME", new, changes)?,
        "nuget_packages" => set_env("NUGET_PACKAGES", new, changes)?,
        "cargo" => set_env("CARGO_HOME", new, changes)?,
        "rustup" => set_env("RUSTUP_HOME", new, changes)?,
        "ollama" => set_env("OLLAMA_MODELS", new, changes)?,
        "vscode_ext" => set_env("VSCODE_EXTENSIONS", new, changes)?,
        "conda" => {
            for (dir, var) in [("pkgs", "CONDA_PKGS_DIRS"), ("envs", "CONDA_ENVS_PATH")] {
                if new.join(dir).is_dir() {
                    set_env(var, &new.join(dir), changes)?;
                }
            }
        }
        "android_sdk" => {
            let sdk = new.join("Sdk");
            set_env("ANDROID_HOME", if sdk.is_dir() { &sdk } else { new }, changes)?;
        }
        "android_home" => {
            set_env("ANDROID_USER_HOME", new, changes)?;
            // Each emulator has an .ini holding its absolute path.
            let old = item.path.to_string_lossy();
            for e in fs::read_dir(new.join("avd")).into_iter().flatten().flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "ini") {
                    if let Ok(text) = fs::read_to_string(&p) {
                        let fixed = text.replace(old.as_ref(), &new.to_string_lossy());
                        if fixed != text {
                            fs::write(&p, fixed).map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
        }
        "m2" => {
            let path = user_profile().join(r".m2\settings.xml");
            let existing = fs::read_to_string(&path).ok();
            let repo = new.to_string_lossy().replace('\\', "/");
            write_file(path, maven_settings(existing.as_deref(), &repo)?, changes)?;
        }
        id if id.starts_with("jb:") => {
            let path = roaming_appdata().join("JetBrains").join(&id[3..]).join("idea.properties");
            let existing = fs::read_to_string(&path).unwrap_or_default();
            let mut lines: Vec<&str> =
                existing.lines().filter(|l| !l.trim_start().starts_with("idea.system.path")).collect();
            let line = format!("idea.system.path={}", new.to_string_lossy().replace('\\', "/"));
            lines.push(&line);
            write_file(path, lines.join("\n") + "\n", changes)?;
        }
        _ => {}
    }
    Ok(())
}

/// Send a cache's future files to another drive.
pub fn redirect_cache(id: &str, root: &Path) -> Result<Vec<Change>, String> {
    let Some(var) = cache_variable(id) else { return Ok(Vec::new()) };
    let dir = root.join("Caches").join(id);
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mut changes = Vec::new();
    let mut result = set_env(var, &dir, &mut changes);
    if result.is_ok() && id == "user_temp" {
        result = set_env("TMP", &dir, &mut changes);
    }
    if let Err(e) = result {
        revert(&changes);
        return Err(e);
    }
    broadcast();
    Ok(changes)
}

/// Undo changes, newest first. Settings edited since are left alone and reported.
pub fn revert(changes: &[Change]) -> Vec<String> {
    let mut warnings = Vec::new();
    for change in changes.iter().rev() {
        if let Err(e) = revert_one(change) {
            warnings.push(e);
        }
    }
    broadcast();
    warnings
}

fn revert_one(change: &Change) -> Result<(), String> {
    match change {
        Change::EnvSet { name, old, new } => {
            if read_user_env(name).map(|v| v.0).as_deref() != Some(new) {
                return Err(format!("{name} was changed since, so it was left alone."));
            }
            let key = env_key(false, KEY_SET_VALUE).map_err(|e| e.to_string())?;
            match old {
                Some((text, expandable)) => {
                    let vtype = if *expandable { REG_EXPAND_SZ } else { REG_SZ };
                    key.set_raw_value(name, &reg_text(text, vtype))
                }
                None => key.delete_value(name),
            }
            .map_err(|e| format!("Could not restore {name}: {e}"))
        }
        Change::EnvRewrite { machine, name, from, to } => {
            let fail = |e: std::io::Error| format!("Could not restore {name}: {e}");
            let v = env_key(*machine, KEY_READ).and_then(|k| k.get_raw_value(name)).map_err(fail)?;
            let text = String::from_reg_value(&v).map_err(fail)?;
            let Some(back) = rewrite_list(&text, to, from) else { return Ok(()) };
            env_key(*machine, KEY_SET_VALUE)
                .and_then(|k| k.set_raw_value(name, &reg_text(&back, v.vtype)))
                .map_err(fail)
        }
        Change::KnownFolder { which, old, new } => {
            if known_folder(which).as_deref() != Some(new) {
                return Err(format!("The {which} folder was changed since, so it was left alone."));
            }
            set_known_folder(which, old)
        }
        Change::Startup { backup } => crate::startup::restore_backup(backup),
        Change::Service { name, start } => crate::services::restore_start(name, *start),
        Change::UninstallKey { backup } => crate::apps::restore_listing(backup),
        Change::Permission { backup } => crate::permissions::restore_backup(backup),
        Change::Telemetry { backup } => crate::telemetry::restore_backup(backup),
        Change::Device { backup } => crate::devices::restore_backup(backup),
        Change::Feature { backup } => crate::optional::restore_backup(backup),
        Change::File { path, old, new } => {
            if fs::read_to_string(path).ok().as_deref() != Some(new) {
                return Err(format!("{} was edited since, so it was left alone.", path.display()));
            }
            match old {
                Some(text) => fs::write(path, text),
                None => fs::remove_file(path),
            }
            .map_err(|e| format!("Could not restore {}: {e}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rewrite_is_exact_and_reversible() {
        let path = r"%SystemRoot%\system32;C:\Ruby33-x64\bin;C:\Ruby33-x64-old\bin;c:\ruby33-X64";
        let moved = rewrite_list(path, r"C:\Ruby33-x64", r"E:\Off\Ruby").unwrap();
        assert_eq!(moved, r"%SystemRoot%\system32;E:\Off\Ruby\bin;C:\Ruby33-x64-old\bin;E:\Off\Ruby");
        let back = rewrite_list(&moved, r"E:\Off\Ruby", r"C:\Ruby33-x64").unwrap();
        assert!(back.eq_ignore_ascii_case(path));
        assert!(rewrite_list(r"%SystemRoot%;C:\x", r"C:\Ruby33-x64", "E:").is_none());
    }

    #[test]
    fn matches_entries_written_with_variables() {
        let from = user_profile().join("scoop");
        let got = rewrite_list(r"%USERPROFILE%\scoop\shims", &from.to_string_lossy(), r"E:\scoop");
        assert_eq!(got.as_deref(), Some(r"E:\scoop\shims"));
    }

    #[test]
    fn registry_type_survives() {
        let v = reg_text(r"%SystemRoot%", REG_EXPAND_SZ);
        assert!(v.vtype == REG_EXPAND_SZ);
        assert_eq!(String::from_reg_value(&v).unwrap(), "%SystemRoot%");
    }

    #[test]
    fn maven_settings_keep_existing_content() {
        let old = "<settings a=\"b\">\n  <!-- <localRepository>x</localRepository> -->\n  <mirrors/>\n</settings>";
        let new = maven_settings(Some(old), "E:/repo").unwrap();
        assert!(new.contains("<mirrors/>") && new.contains("<localRepository>E:/repo<"));
        assert!(maven_settings(Some(&new), "E:/other").is_err());
        assert!(maven_settings(None, "E:/repo").unwrap().contains("E:/repo"));
    }
}
