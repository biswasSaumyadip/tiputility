//! List Windows optional features and turn them on or off after confirmation.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action};
use crate::retarget::Change;
use crate::winutil::{is_admin, now_string};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct FeatureItem {
    pub id: String,
    pub name: String,
    pub feature: String,
    pub value: String,
    pub on: bool,
    pub locked: bool,
    pub lock_reason: String,
}

#[derive(Default)]
pub struct FeatureState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<FeatureItem>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    feature: String,
    old_on: bool,
    new_on: bool,
}

pub fn run_list(state: Arc<Mutex<FeatureState>>, generation: u64) {
    lock(&state).stage = "Reading Windows optional features".into();
    let items = list();
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(items);
        slot.running = false;
        slot.stage.clear();
    }
}

pub fn list() -> Vec<FeatureItem> {
    let admin = is_admin();
    let mut items: Vec<FeatureItem> = query()
        .into_iter()
        .filter_map(|row| item_from_row(row, admin))
        .collect();
    items.sort_by(|a, b| b.on.cmp(&a.on).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    items
}

pub fn set_on(item: &FeatureItem, on: bool, dry_run: bool) -> Result<(), String> {
    if item.locked {
        return Err(if item.lock_reason.is_empty() {
            "This optional feature stays protected.".into()
        } else {
            item.lock_reason.clone()
        });
    }
    if item.on == on {
        return Err("That optional feature is already set that way.".into());
    }
    if !safe_name(&item.feature) {
        return Err("That optional feature name is not allowed.".into());
    }
    if dry_run {
        return Ok(());
    }
    apply(&item.feature, on)?;
    let backup = serde_json::to_string(&Backup {
        feature: item.feature.clone(),
        old_on: item.on,
        new_on: on,
    })
    .map_err(|e| e.to_string())?;
    record(item, on, backup)
}

pub fn restore_backup(text: &str) -> Result<(), String> {
    let backup: Backup = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !safe_name(&backup.feature) {
        return Err("That optional feature name is not allowed.".into());
    }
    let current = current_on(&backup.feature)?;
    if current != backup.new_on {
        return Err("This optional feature was changed since, so it was left alone.".into());
    }
    apply(&backup.feature, backup.old_on)
}

fn item_from_row(row: FeatureRow, admin: bool) -> Option<FeatureItem> {
    if !safe_name(&row.feature) {
        return None;
    }
    let on = row.state == 1;
    let (locked, lock_reason, value) = match row.state {
        1 => lock_change(admin, "On"),
        2 => lock_change(admin, "Off"),
        3 => (true, "Windows does not have this feature payload on this PC.".into(), "Absent"),
        _ => (true, "Windows did not report a usable state for this feature.".into(), "Unknown"),
    };
    let name = if row.caption.is_empty() {
        row.feature.clone()
    } else {
        row.caption
    };
    Some(FeatureItem {
        id: format!("feature:{}", row.feature),
        name,
        feature: row.feature.clone(),
        value: value.into(),
        on,
        locked,
        lock_reason,
    })
}

fn lock_change(admin: bool, value: &'static str) -> (bool, String, &'static str) {
    if admin {
        (false, String::new(), value)
    } else {
        (true, "Changing optional features needs administrator rights.".into(), value)
    }
}

fn apply(feature: &str, on: bool) -> Result<(), String> {
    if !is_admin() {
        return Err("Changing optional features needs administrator rights.".into());
    }
    if !safe_name(feature) {
        return Err("That optional feature name is not allowed.".into());
    }
    let action = if on { "/Enable-Feature" } else { "/Disable-Feature" };
    let out = Command::new("dism")
        .args([
            "/Online",
            action,
            &format!("/FeatureName:{feature}"),
            "/NoRestart",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not start DISM: {e}"))?;
    let code = out.status.code().unwrap_or(1);
    if code != 0 && code != 3010 {
        let text = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        let message = [text.trim(), err.trim()]
            .into_iter()
            .find(|part| !part.is_empty())
            .unwrap_or("Windows would not change that optional feature.");
        return Err(message.to_string());
    }
    Ok(())
}

fn record(item: &FeatureItem, on: bool, backup: String) -> Result<(), String> {
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: item.name.clone(),
        action: if on { Action::FeatureOn } else { Action::FeatureOff },
        from: item.feature.clone().into(),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::Feature { backup }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

fn current_on(feature: &str) -> Result<bool, String> {
    query()
        .into_iter()
        .find(|row| row.feature == feature)
        .map(|row| row.state == 1)
        .ok_or_else(|| "That optional feature is no longer listed.".into())
}

fn query() -> Vec<FeatureRow> {
    let Ok(text) = run(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "Get-CimInstance -ClassName Win32_OptionalFeature | ForEach-Object { $_.Name + \"`t\" + $_.InstallState + \"`t\" + $_.Caption }",
        ],
    ) else {
        return Vec::new();
    };
    parse_rows(&text)
}

fn parse_rows(text: &str) -> Vec<FeatureRow> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let mut parts = line.splitn(3, '\t');
        let Some(feature) = parts.next() else { continue };
        let Some(state) = parts.next() else { continue };
        let caption = parts.next().unwrap_or("").trim();
        let Ok(state) = state.trim().parse::<u32>() else { continue };
        if feature.is_empty() {
            continue;
        }
        rows.push(FeatureRow {
            feature: feature.trim().to_string(),
            state,
            caption: caption.to_string(),
        });
    }
    rows
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not start {program}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && text.trim().is_empty() {
        return Err(format!("{program} failed."));
    }
    Ok(text)
}

struct FeatureRow {
    feature: String,
    state: u32,
    caption: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_caption_and_rejects_unsafe_names() {
        let rows = parse_rows("Microsoft-Windows-Subsystem-Linux\t1\tWindows Subsystem for Linux\r\nbad name\t2\tNope\r\nNetFx3\t1\t.NET Framework 3.5\r\n");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].caption, "Windows Subsystem for Linux");
        assert!(safe_name("Microsoft-Windows-Subsystem-Linux"));
        assert!(!safe_name("bad name"));
        assert!(!safe_name("NetFx3;calc"));
    }

    #[test]
    fn lists_wsl_and_dotnet() {
        let items = list();
        assert!(items.iter().any(|item| item.feature == "Microsoft-Windows-Subsystem-Linux"));
        assert!(items.iter().any(|item| item.feature == "NetFx3"));
        assert!(items.iter().any(|item| item.feature == "Microsoft-Hyper-V-All"));
    }

    #[test]
    fn optional_feature_change_stays_locked_without_admin() {
        if is_admin() {
            return;
        }
        let Some(item) = list().into_iter().find(|item| item.feature == "TelnetClient") else {
            panic!("Telnet Client should be listed");
        };
        assert!(item.locked);
        assert!(set_on(&item, true, true).is_err());
    }

    #[test]
    fn dry_run_does_not_need_a_real_change_when_locked() {
        let Some(item) = list().into_iter().find(|item| !item.on) else {
            return;
        };
        if item.locked {
            assert!(set_on(&item, true, true).is_err());
        } else {
            set_on(&item, true, true).expect("dry run");
            assert!(!current_on(&item.feature).unwrap());
        }
    }
}
