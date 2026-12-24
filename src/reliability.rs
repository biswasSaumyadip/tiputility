//! Read last boot, unexpected shutdowns, recent crashes, and disk errors.

use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::model::lock;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Boot,
    Shutdown,
    Crash,
    Disk,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Boot => "Last boot",
            Self::Shutdown => "Unexpected shutdowns",
            Self::Crash => "Recent crashes",
            Self::Disk => "Disk errors",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReliabilityItem {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub detail: String,
    pub when: String,
}

#[derive(Default)]
pub struct ReliabilityState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<ReliabilityItem>>,
}

pub fn run_list(state: Arc<Mutex<ReliabilityState>>, generation: u64) {
    lock(&state).stage = "Reading Windows reliability logs".into();
    let items = list();
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.result = Some(items);
        slot.running = false;
        slot.stage.clear();
    }
}

pub fn list() -> Vec<ReliabilityItem> {
    let mut items = parse_rows(&query());
    items = collapse_disk(items);
    items.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then(b.when.cmp(&a.when))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

fn query() -> String {
    run(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            r#"
$ErrorActionPreference='SilentlyContinue'
function T($d){ if($d){ $d.ToString('yyyy-MM-dd HH:mm') } else { '' } }
function C($s){ if(-not $s){ return '' }; (($s -replace '[\t\r\n]+',' ').Trim()) }
function AppName($msg, $fallback){
  if($msg -match 'Faulting application name: ([^,]+)'){ return $Matches[1].Trim() }
  if($msg -match 'The program ([^ ]+) '){ return $Matches[1].Trim() }
  if($fallback){ return $fallback }
  'App'
}
$os=Get-CimInstance Win32_OperatingSystem
if($os){ 'boot' + "`t" + (T $os.LastBootUpTime) + "`tLast boot`t" }
$shutdowns=@(Get-WinEvent -FilterHashtable @{LogName='System'; Id=6008} -MaxEvents 10)
foreach($e in $shutdowns){ 'shutdown' + "`t" + (T $e.TimeCreated) + "`tUnexpected shutdown`t" + (C $e.Message) }
$power=@(Get-WinEvent -FilterHashtable @{LogName='System'; Id=41; ProviderName='Microsoft-Windows-Kernel-Power'} -MaxEvents 10)
foreach($e in $power){
  $near=$false
  foreach($s in $shutdowns){ if([math]::Abs(($e.TimeCreated - $s.TimeCreated).TotalMinutes) -le 10){ $near=$true } }
  if(-not $near){ 'shutdown' + "`t" + (T $e.TimeCreated) + "`tUnexpected shutdown`t" + (C $e.Message) }
}
foreach($e in @(Get-WinEvent -FilterHashtable @{LogName='System'; Id=1001; ProviderName='Microsoft-Windows-WER-SystemErrorReporting'} -MaxEvents 10)){
  'crash' + "`t" + (T $e.TimeCreated) + "`tWindows`tBlue screen"
}
foreach($e in @(Get-WinEvent -FilterHashtable @{LogName='Application'; Id=1000; ProviderName='Application Error'} -MaxEvents 20)){
  'crash' + "`t" + (T $e.TimeCreated) + "`t" + (AppName $e.Message $e.ProviderName) + "`tCrash"
}
foreach($e in @(Get-WinEvent -FilterHashtable @{LogName='Application'; Id=1002; ProviderName='Application Hang'} -MaxEvents 10)){
  'crash' + "`t" + (T $e.TimeCreated) + "`t" + (AppName $e.Message $e.ProviderName) + "`tHang"
}
$disk=@()
foreach($p in @('disk','Ntfs','Microsoft-Windows-Ntfs','storahci','stornvme','partmgr','volmgr')){
  $disk += @(Get-WinEvent -FilterHashtable @{LogName='System'; ProviderName=$p; Level=2,3} -MaxEvents 20)
}
$disk | Sort-Object TimeCreated -Descending | Select-Object -First 20 | ForEach-Object {
  'disk' + "`t" + (T $_.TimeCreated) + "`t" + $_.ProviderName + "`t" + (C $_.Message)
}
"#,
        ],
    )
    .unwrap_or_default()
}

fn parse_rows(text: &str) -> Vec<ReliabilityItem> {
    let mut items = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        let mut parts = line.splitn(4, '\t');
        let Some(kind) = parts.next() else { continue };
        let Some(when) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let detail = parts.next().unwrap_or("").trim();
        let Some(kind) = parse_kind(kind.trim()) else { continue };
        let name = name.trim();
        let when = when.trim();
        if name.is_empty() || when.is_empty() {
            continue;
        }
        items.push(ReliabilityItem {
            id: format!("{}:{when}:{name}:{i}", kind.label()),
            kind,
            name: name.to_string(),
            detail: detail.to_string(),
            when: when.to_string(),
        });
    }
    items
}

fn parse_kind(text: &str) -> Option<Kind> {
    match text {
        "boot" => Some(Kind::Boot),
        "shutdown" => Some(Kind::Shutdown),
        "crash" => Some(Kind::Crash),
        "disk" => Some(Kind::Disk),
        _ => None,
    }
}

fn collapse_disk(items: Vec<ReliabilityItem>) -> Vec<ReliabilityItem> {
    let mut kept = Vec::new();
    let mut groups: BTreeMap<(String, String, String), (ReliabilityItem, usize)> = BTreeMap::new();
    for item in items {
        if item.kind != Kind::Disk {
            kept.push(item);
            continue;
        }
        let key = (item.when.clone(), item.name.clone(), item.detail.clone());
        groups
            .entry(key)
            .and_modify(|(_, count)| *count += 1)
            .or_insert((item, 1));
    }
    for ((_, _, _), (mut item, count)) in groups {
        if count > 1 {
            item.name = format!("{} · {count}", item.name);
        }
        kept.push(item);
    }
    kept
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_boot_crash_and_skips_unknown() {
        let rows = parse_rows(
            "boot\t2026-12-24 18:30\tLast boot\t\r\ncrash\t2026-12-24 18:29\tbrave.exe\tHang\r\nnoise\t2026-12-24 18:00\tNope\t\r\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, Kind::Boot);
        assert_eq!(rows[1].name, "brave.exe");
        assert_eq!(rows[1].detail, "Hang");
    }

    #[test]
    fn collapse_groups_repeated_disk_errors() {
        let rows = parse_rows(
            "disk\t2026-12-17 17:56\tNtfs\tSame error\r\ndisk\t2026-12-17 17:56\tNtfs\tSame error\r\ndisk\t2026-12-09 23:35\tNtfs\tOther error\r\n",
        );
        let collapsed = collapse_disk(rows);
        assert_eq!(collapsed.len(), 2);
        assert!(collapsed.iter().any(|item| item.name == "Ntfs · 2"));
        assert!(collapsed.iter().any(|item| item.name == "Ntfs" && item.when == "2026-12-09 23:35"));
    }

    #[test]
    fn lists_last_boot() {
        let items = list();
        assert!(items.iter().any(|item| item.kind == Kind::Boot && item.name == "Last boot"));
    }
}
