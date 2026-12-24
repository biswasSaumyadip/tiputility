use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

use crate::model::lock;
use crate::winutil::{folder_size, shell_open};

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
}
