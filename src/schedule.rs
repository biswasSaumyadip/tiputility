//! Settings and a limited scheduled cache clean. Never deletes, moves, or empties the bin.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::browser;
use crate::job::{self, Options, ScheduledClean};
use crate::model::{Action, JobState, ScanState};
use crate::scan;
use crate::winutil::{drive_space, now_string};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TASK: &str = crate::brand::TASK;
const LOW_SPACE: u64 = 15 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub dry_run: bool,
    pub scheduled: bool,
    pub daily: bool,
    pub when_low: bool,
    pub drive: char,
    pub cache_ids: Vec<String>,
    pub last_run: String,
    pub last_result: String,
    #[serde(default)]
    pub excludes: Vec<String>,
    #[serde(default = "default_true")]
    pub tray_warn: bool,
    #[serde(default = "default_installer_days")]
    pub installer_days: u64,
}

fn default_true() -> bool {
    true
}

fn default_installer_days() -> u64 {
    30
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dry_run: false,
            scheduled: false,
            daily: true,
            when_low: false,
            drive: 'C',
            cache_ids: default_ids(),
            last_run: String::new(),
            last_result: String::new(),
            excludes: Vec::new(),
            tray_warn: true,
            installer_days: 30,
        }
    }
}

pub fn default_ids() -> Vec<String> {
    [
        "user_temp",
        "pip_cache",
        "npm_cache",
        "yarn_cache",
        "pnpm_cache",
        "nuget_http",
        "go_build",
        "crash_dumps",
        "d3d_cache",
        "cursor_compile",
        "inet_cache",
        "thumbcache",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn file() -> PathBuf {
    crate::brand::data_dir().join("settings.json")
}

pub fn load() -> Settings {
    fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(settings: &Settings) -> Result<(), String> {
    let path = file();
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(path, serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn exe() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| crate::brand::EXE.into())
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let out = Command::new("schtasks")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn apply_task(settings: &Settings) -> Result<(), String> {
    let _ = schtasks(&["/Delete", "/TN", TASK, "/F"]);
    if !settings.scheduled {
        return Ok(());
    }
    let tr = format!("\"{}\" --scheduled-clean", exe());
    if settings.when_low && !settings.daily {
        schtasks(&["/Create", "/TN", TASK, "/SC", "HOURLY", "/TR", &tr, "/F"])
    } else {
        schtasks(&["/Create", "/TN", TASK, "/SC", "DAILY", "/TR", &tr, "/F"])
    }
}

fn allowed(id: &str, settings: &Settings) -> bool {
    settings.cache_ids.iter().any(|c| c == id) && !browser::is_privacy_id(id)
}

pub fn run_cli() -> i32 {
    let mut settings = load();
    if settings.when_low {
        let free = drive_space(settings.drive).map(|d| d.free).unwrap_or(u64::MAX);
        if free >= LOW_SPACE && !settings.daily {
            settings.last_run = now_string();
            settings.last_result = format!("Skipped: {} still has enough free space.", settings.drive);
            let _ = save(&settings);
            return 0;
        }
        if free >= LOW_SPACE && settings.daily && settings.when_low {
            // Daily still runs; low-space is an extra hourly check when daily is off.
        }
    }
    let scan = Arc::new(Mutex::new(ScanState { generation: 1, ..Default::default() }));
    scan::run_scan(scan.clone(), settings.drive, 1);
    let items = scan.lock().unwrap_or_else(|e| e.into_inner()).result.clone().unwrap_or_default();
    let chosen: Vec<_> = items
        .into_iter()
        .filter(|i| i.action == Action::Clean || i.options.contains(&Action::Clean))
        .filter(|i| allowed(&i.id, &settings))
        .map(|mut i| {
            i.action = Action::Clean;
            i.selected = true;
            i
        })
        .collect();
    let job = Arc::new(Mutex::new(JobState::default()));
    job::run_scheduled(
        job.clone(),
        chosen,
        Options { dest: None, link: false, redirect_caches: false, dry_run: settings.dry_run },
        &settings.cache_ids,
        ScheduledClean::from_cli(),
    );
    let state = job.lock().unwrap_or_else(|e| e.into_inner());
    settings.last_run = now_string();
    settings.last_result = if settings.dry_run {
        format!("Dry run finished with {} errors.", state.totals.errors)
    } else {
        format!("Freed {} bytes, {} errors.", state.totals.freed, state.totals.errors)
    };
    let _ = save(&settings);
    if state.totals.errors > 0 { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_ids_are_not_scheduled() {
        let settings = Settings { cache_ids: vec!["Chrome:Default:Cookies".into(), "user_temp".into()], ..Settings::default() };
        assert!(!allowed("Chrome:Default:Cookies", &settings));
        assert!(allowed("user_temp", &settings));
        assert!(!allowed("hibernate", &settings));
    }
}
