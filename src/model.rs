use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Action {
    /// Permanently clear a disposable cache.
    Clean,
    Move,
    Recycle,
    Delete,
    EmptyBin,
    HibernateOff,
    StartupOff,
    StartupOn,
    DismCleanup,
    Compact,
    ClearClipboard,
    SetPowerPlan,
    SetVisualFx,
    ServiceOff,
    ServiceOn,
    /// Remove one broken Uninstall listing after a backup.
    RemoveListing,
    PermissionAllow,
    PermissionDeny,
    PermissionAsk,
    PrivacyOn,
    PrivacyOff,
    DeviceForget,
    DeviceRemove,
    FeatureOn,
    FeatureOff,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Move => "Move",
            Self::Recycle => "Recycle Bin",
            Self::Delete => "Delete permanently",
            Self::EmptyBin => "Empty",
            Self::HibernateOff => "Turn off",
            Self::StartupOff => "Disable",
            Self::StartupOn => "Enable",
            Self::DismCleanup => "Clean WinSxS",
            Self::Compact => "Compact",
            Self::ClearClipboard => "Clear",
            Self::SetPowerPlan => "Use this plan",
            Self::SetVisualFx => "Apply",
            Self::ServiceOff => "Disable",
            Self::ServiceOn => "Enable",
            Self::RemoveListing => "Remove listing",
            Self::PermissionAllow => "Allow",
            Self::PermissionDeny => "Deny",
            Self::PermissionAsk => "Ask",
            Self::PrivacyOn => "Turn on",
            Self::PrivacyOff => "Turn off",
            Self::DeviceForget => "Forget",
            Self::DeviceRemove => "Remove",
            Self::FeatureOn => "Turn on",
            Self::FeatureOff => "Turn off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low risk",
            Self::Medium => "Some risk",
            Self::High => "High risk",
        }
    }

    pub fn advice(self) -> &'static str {
        match self {
            Self::Low => "Suggestion: Clean is enough for caches. Delete removes everything, including recent files. For personal files, prefer the Recycle Bin.",
            Self::Medium => "Suggestion: Close the app that uses this first. Prefer Move or the Recycle Bin. Delete only if you are sure you do not need it.",
            Self::High => "Suggestion: Move this instead of deleting. Close apps that use it first. Deleting can remove installed programs or toolchains.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Cache,
    Folder,
    File,
    Windows,
    Browser,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub id: String,
    pub title: String,
    pub path: PathBuf,
    pub detail: String,
    pub size: u64,
    pub risk: Risk,
    pub section: Section,
    /// Empty when the item can only be handled inside another app.
    pub options: Vec<Action>,
    pub action: Action,
    pub selected: bool,
    /// Delete what is inside, keep the folder itself.
    pub contents_only: bool,
    /// Only touch files with this name prefix.
    pub prefix: Option<&'static str>,
    /// Leave files changed within this many hours alone.
    pub min_age_hours: u64,
    /// Leave a link at the old path after a move.
    pub link: bool,
}

#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub letter: char,
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

#[derive(Default)]
pub struct ScanState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub fraction: f32,
    pub result: Option<Vec<Suggestion>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub level: Level,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct Totals {
    pub freed: u64,
    pub recycled: u64,
    pub skipped: u64,
    pub errors: u64,
}

#[derive(Clone, Debug, Default)]
pub struct JobState {
    pub running: bool,
    pub cancel: bool,
    pub total: u64,
    pub done: u64,
    pub current: String,
    pub log: Vec<LogLine>,
    pub totals: Totals,
    pub skipped_paths: Vec<std::path::PathBuf>,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = n as f64;
    let mut unit = 0;
    while val >= 1024.0 && unit < UNITS.len() - 1 {
        val /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{val:.1} {}", UNITS[unit])
    }
}
