//! Find which apps have a file open, then close one only after the user confirms.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use walkdir::WalkDir;
use windows_sys::Win32::Foundation::{CloseHandle, BOOL, ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RmCritical, RmExplorer, RM_PROCESS_INFO,
    CCH_RM_SESSION_KEY,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};

use crate::model::lock;
use crate::winutil::{is_link, is_reparse, normalize_path, wide};

const FILE_CAP: usize = 300;

#[derive(Clone, Debug)]
pub struct LockHolder {
    pub pid: u32,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub critical: bool,
}

#[derive(Default)]
pub struct LockState {
    pub running: bool,
    pub generation: u64,
    pub truncated: bool,
    pub result: Option<Result<Vec<LockHolder>, String>>,
}

pub fn run_scan(state: Arc<Mutex<LockState>>, path: PathBuf, generation: u64) {
    let outcome = who_locks(&path);
    let mut slot = lock(&state);
    if slot.generation == generation {
        slot.truncated = outcome.as_ref().map(|(_, truncated)| *truncated).unwrap_or(false);
        slot.result = Some(outcome.map(|(holders, _)| holders));
        slot.running = false;
    }
}

/// Apps that currently have this file, or files in this folder, open.
pub fn who_locks(path: &Path) -> Result<(Vec<LockHolder>, bool), String> {
    let path = checked_path(path)?;
    let (files, truncated) = files_to_check(&path)?;
    if files.is_empty() {
        return Ok((Vec::new(), truncated));
    }
    let holders = restart_manager_list(&files)?;
    Ok((holders, truncated))
}

/// Ask the app to close, then force it only if it stays open. Critical processes stay protected.
pub fn close_holder(holder: &LockHolder) -> Result<(), String> {
    if holder.critical || holder.pid == std::process::id() || holder.pid <= 4 {
        return Err("That process is protected. Close it yourself if you really need to.".into());
    }
    request_close(holder.pid);
    if wait_until_gone(holder.pid, Duration::from_secs(2)) {
        return Ok(());
    }
    terminate(holder.pid)?;
    if wait_until_gone(holder.pid, Duration::from_secs(2)) {
        Ok(())
    } else {
        Err("The app is still running. Close it yourself and check again.".into())
    }
}

fn checked_path(path: &Path) -> Result<PathBuf, String> {
    let Some(path) = normalize_path(path) else {
        return Err("That path is not allowed.".into());
    };
    if crate::winutil::drive_of(&path).is_some_and(|letter| path == crate::winutil::drive_root(letter)) {
        return Err("Pick a file or folder, not a whole drive.".into());
    }
    if !path.exists() {
        return Err("That file or folder is not there.".into());
    }
    Ok(path)
}

fn files_to_check(path: &Path) -> Result<(Vec<PathBuf>, bool), String> {
    if path.is_file() {
        return Ok((vec![path.to_path_buf()], false));
    }
    if !path.is_dir() {
        return Err("Pick a file or folder.".into());
    }
    let mut files = Vec::new();
    let mut truncated = false;
    for entry in WalkDir::new(path).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        let p = entry.path();
        if p == path {
            continue;
        }
        if is_link(p) || entry.metadata().map(|m| is_reparse(&m)).unwrap_or(false) {
            continue;
        }
        if entry.file_type().is_file() {
            files.push(p.to_path_buf());
            if files.len() >= FILE_CAP {
                truncated = true;
                break;
            }
        }
    }
    Ok((files, truncated))
}

fn restart_manager_list(files: &[PathBuf]) -> Result<Vec<LockHolder>, String> {
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let start = unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) };
    if start != ERROR_SUCCESS {
        return Err("Windows Restart Manager could not start.".into());
    }
    let result = register_and_list(session, files);
    unsafe { RmEndSession(session) };
    result
}

fn register_and_list(session: u32, files: &[PathBuf]) -> Result<Vec<LockHolder>, String> {
    let wide_files: Vec<Vec<u16>> = files.iter().map(|p| wide(p)).collect();
    let ptrs: Vec<*const u16> = wide_files.iter().map(|w| w.as_ptr()).collect();
    let registered = unsafe { RmRegisterResources(session, ptrs.len() as u32, ptrs.as_ptr(), 0, null(), 0, null()) };
    if registered != ERROR_SUCCESS {
        return Err("Windows could not check those files.".into());
    }
    let mut needed = 0u32;
    let mut count = 0u32;
    let mut reasons = 0u32;
    let first = unsafe { RmGetList(session, &mut needed, &mut count, null_mut(), &mut reasons) };
    if first == ERROR_SUCCESS && needed == 0 {
        return Ok(Vec::new());
    }
    if first != ERROR_SUCCESS && first != ERROR_MORE_DATA {
        return Err("Windows could not list the apps using those files.".into());
    }
    let mut info = vec![unsafe { std::mem::zeroed::<RM_PROCESS_INFO>() }; needed as usize];
    count = needed;
    let second = unsafe { RmGetList(session, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons) };
    if second != ERROR_SUCCESS {
        return Err("Windows could not list the apps using those files.".into());
    }
    let mut holders = Vec::new();
    for item in info.into_iter().take(count as usize) {
        let pid = item.Process.dwProcessId;
        if pid == 0 {
            continue;
        }
        let name = wide_to_string(&item.strAppName);
        let service = wide_to_string(&item.strServiceShortName);
        let path = process_path(pid).unwrap_or_default();
        let kind = kind_label(item.ApplicationType, &service);
        let critical = is_critical(pid, item.ApplicationType, &name, &path);
        holders.push(LockHolder {
            pid,
            name: if name.is_empty() { format!("Process {pid}") } else { name },
            path,
            kind,
            critical,
        });
    }
    holders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
    holders.dedup_by(|a, b| a.pid == b.pid);
    Ok(holders)
}

fn kind_label(kind: i32, service: &str) -> String {
    if !service.is_empty() {
        format!("Service {service}")
    } else if kind == RmCritical {
        "Critical".into()
    } else if kind == RmExplorer {
        "Explorer".into()
    } else {
        "App".into()
    }
}

fn is_critical(pid: u32, kind: i32, name: &str, path: &str) -> bool {
    if pid == std::process::id() || pid <= 4 || kind == RmCritical || kind == RmExplorer {
        return true;
    }
    let file = Path::new(path)
        .file_name()
        .or_else(|| Path::new(name).file_name())
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| name.to_ascii_lowercase());
    matches!(
        file.as_str(),
        "csrss.exe"
            | "wininit.exe"
            | "winlogon.exe"
            | "smss.exe"
            | "services.exe"
            | "lsass.exe"
            | "svchost.exe"
            | "dwm.exe"
            | "explorer.exe"
            | "fontdrvhost.exe"
            | "diskwise.exe"
    )
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 260];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..size as usize]))
    }
}

fn request_close(pid: u32) {
    unsafe {
        EnumWindows(Some(enum_close), pid as LPARAM);
    }
}

unsafe extern "system" fn enum_close(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut found = 0u32;
    GetWindowThreadProcessId(hwnd, &mut found);
    if found == lparam as u32 && IsWindowVisible(hwnd) != 0 {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    1
}

fn wait_until_gone(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !process_alive(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    !process_alive(pid)
}

fn process_alive(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

fn terminate(pid: u32) -> Result<(), String> {
    unsafe {
        let handle: HANDLE = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return Err("Windows would not let DiskWise close that app. Close it yourself.".into());
        }
        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            Err("Windows would not let DiskWise close that app. Close it yourself.".into())
        } else {
            Ok(())
        }
    }
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};

    #[test]
    fn rejects_drive_roots_and_traversal() {
        assert!(who_locks(Path::new(r"C:\")).is_err());
        assert!(who_locks(Path::new(r"C:\Users\..\Windows")).is_err());
    }

    #[test]
    fn finds_the_process_holding_a_file() {
        let dir = std::env::temp_dir().join("diskwise-lock-test");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("held.txt");
        fs::write(&file, b"lock").unwrap();
        let held = OpenOptions::new().read(true).write(true).open(&file).unwrap();
        let (holders, _) = who_locks(&file).unwrap();
        drop(held);
        let _ = fs::remove_file(&file);
        assert!(holders.iter().any(|h| h.pid == std::process::id()), "{holders:?}");
    }

    #[test]
    fn refuses_to_close_this_process() {
        let holder = LockHolder {
            pid: std::process::id(),
            name: "DiskWise".into(),
            path: String::new(),
            kind: "App".into(),
            critical: true,
        };
        assert!(close_holder(&holder).is_err());
    }
}
