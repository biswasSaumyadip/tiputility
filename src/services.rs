//! List Windows services and change start type with a backup that History can restore.

use std::fs;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QueryServiceConfigW,
    ChangeServiceConfigW, ENUM_SERVICE_STATUS_PROCESSW, QUERY_SERVICE_CONFIGW, SC_ENUM_PROCESS_INFO,
    SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG,
    SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG, SERVICE_RUNNING,
    SERVICE_STATE_ALL, SERVICE_WIN32,
};

use crate::history::{self, Entry, Status};
use crate::model::{lock, Action, Risk};
use crate::retarget::Change;
use crate::winutil::{now_string, wide, windows_dir};

#[derive(Clone, Debug)]
pub struct ServiceItem {
    pub name: String,
    pub display: String,
    pub path: String,
    pub start: u32,
    pub running: bool,
    pub risk: Risk,
    pub locked: bool,
}

impl ServiceItem {
    pub fn disabled(&self) -> bool {
        self.start == SERVICE_DISABLED
    }
}

#[derive(Default)]
pub struct ServiceState {
    pub running: bool,
    pub generation: u64,
    pub stage: String,
    pub result: Option<Vec<ServiceItem>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Backup {
    name: String,
    start: u32,
}

fn start_label(start: u32) -> &'static str {
    match start {
        SERVICE_AUTO_START => "Automatic",
        SERVICE_DEMAND_START => "Manual",
        SERVICE_DISABLED => "Disabled",
        _ => "Other",
    }
}

pub fn start_text(item: &ServiceItem) -> String {
    let state = if item.running { "Running" } else { "Stopped" };
    format!("{}  ·  {}", start_label(item.start), state)
}

fn protected(name: &str, path: &str) -> bool {
    let n = name.to_lowercase();
    let p = path.to_lowercase();
    let win = windows_dir().to_string_lossy().to_lowercase();
    p.contains(&win)
        || [
            "rpcss", "dcomlaunch", "rpceptmapper", "plugplay", "power", "eventlog", "windefend", "mpssvc",
            "bfe", "schedule", "brokerinfrastructure", "lsm", "samss", "winmgmt", "dhcp", "dnscache",
            "nsi", "nlasvc", "audiosrv", "themes", "profsvc", "usermanager", "gpsvc", "cryptsvc",
            "trustedinstaller", "wuauserv", "bits", "lanmanworkstation", "lanmanserver",
        ]
        .contains(&n.as_str())
}

fn wide_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn open_manager(access: u32) -> Result<SC_HANDLE, String> {
    let handle = unsafe { OpenSCManagerW(null(), null(), access) };
    if handle.is_null() {
        Err("Windows could not open the service list.".into())
    } else {
        Ok(handle)
    }
}

pub fn list() -> Vec<ServiceItem> {
    let Ok(manager) = open_manager(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE) else { return Vec::new() };
    let mut needed = 0;
    let mut returned = 0;
    let mut resume = 0;
    unsafe {
        EnumServicesStatusExW(
            manager,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            null_mut(),
            0,
            &mut needed,
            &mut returned,
            &mut resume,
            null(),
        );
    }
    let mut buf = vec![0u8; needed as usize + 256];
    resume = 0;
    let ok = unsafe {
        EnumServicesStatusExW(
            manager,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut needed,
            &mut returned,
            &mut resume,
            null(),
        )
    };
    let mut out = Vec::new();
    if ok != 0 {
        let entries = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, returned as usize) };
        for entry in entries {
            let name = wide_to_string(entry.lpServiceName);
            let display = wide_to_string(entry.lpDisplayName);
            let (path, start) = query(&name).unwrap_or_default();
            let locked = protected(&name, &path);
            let risk = if locked {
                Risk::High
            } else if path.to_lowercase().contains("microsoft") {
                Risk::Medium
            } else {
                Risk::Low
            };
            out.push(ServiceItem {
                running: entry.ServiceStatusProcess.dwCurrentState == SERVICE_RUNNING,
                name,
                display,
                path,
                start,
                risk,
                locked,
            });
        }
    }
    unsafe { CloseServiceHandle(manager) };
    out.sort_by_key(|s| s.display.to_lowercase());
    out
}

fn query(name: &str) -> Option<(String, u32)> {
    let manager = open_manager(SC_MANAGER_CONNECT).ok()?;
    let service = unsafe { OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_CONFIG) };
    if service.is_null() {
        unsafe { CloseServiceHandle(manager) };
        return None;
    }
    let mut needed = 0;
    unsafe { QueryServiceConfigW(service, null_mut(), 0, &mut needed) };
    let mut buf = vec![0u8; needed as usize + 16];
    let ok = unsafe { QueryServiceConfigW(service, buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW, buf.len() as u32, &mut needed) };
    let result = if ok != 0 {
        let cfg = unsafe { &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
        Some((wide_to_string(cfg.lpBinaryPathName), cfg.dwStartType))
    } else {
        None
    };
    unsafe {
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
    }
    result
}

fn set_start(name: &str, start: u32) -> Result<(), String> {
    let manager = open_manager(SC_MANAGER_CONNECT)?;
    let service = unsafe { OpenServiceW(manager, wide(name).as_ptr(), SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG) };
    if service.is_null() {
        unsafe { CloseServiceHandle(manager) };
        return Err("Changing this service needs administrator rights.".into());
    }
    let ok = unsafe {
        ChangeServiceConfigW(
            service,
            SERVICE_NO_CHANGE,
            start,
            SERVICE_NO_CHANGE,
            null(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
            null(),
        )
    };
    unsafe {
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
    }
    if ok == 0 {
        Err("Windows refused to change this service. Restart as administrator and try again.".into())
    } else {
        Ok(())
    }
}

fn backup_path(name: &str) -> std::path::PathBuf {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    crate::brand::data_dir().join("service-backups").join(format!("{safe}.json"))
}

pub fn disable(item: &ServiceItem) -> Result<(), String> {
    if item.locked {
        return Err("This Windows service stays protected.".into());
    }
    if item.start == SERVICE_DISABLED {
        return Err("This service is already disabled.".into());
    }
    let backup = Backup { name: item.name.clone(), start: item.start };
    let path = backup_path(&item.name);
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&path, serde_json::to_vec_pretty(&backup).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    set_start(&item.name, SERVICE_DISABLED)?;
    record(item, Action::ServiceOff, backup.start)
}

pub fn enable(item: &ServiceItem) -> Result<(), String> {
    let path = backup_path(&item.name);
    let start = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Backup>(&t).ok())
        .map(|b| b.start)
        .unwrap_or(SERVICE_DEMAND_START);
    set_start(&item.name, start)?;
    let _ = fs::remove_file(path);
    record(item, Action::ServiceOn, start)
}

pub fn restore_start(name: &str, start: u32) -> Result<(), String> {
    set_start(name, start)
}

fn record(item: &ServiceItem, action: Action, start: u32) -> Result<(), String> {
    let mut entry = Entry {
        id: 0,
        when: now_string(),
        title: item.display.clone(),
        action,
        from: item.name.clone().into(),
        to: None,
        size: 0,
        linked: false,
        changes: vec![Change::Service { name: item.name.clone(), start }],
        status: Status::Done,
    };
    history::put(&mut entry)
}

pub fn run_list(state: Arc<Mutex<ServiceState>>, generation: u64) {
    lock(&state).stage = "Reading Windows services".into();
    let items = list();
    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.stage.clear();
    s.result = Some(items);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_services_stay_protected() {
        assert!(protected("RpcSs", r"C:\Windows\system32\svchost.exe"));
        assert!(protected("SomeSvc", r"C:\Windows\System32\svchost.exe"));
        assert!(!protected("RazerCortex", r"C:\Program Files\Razer\svc.exe"));
    }
}
