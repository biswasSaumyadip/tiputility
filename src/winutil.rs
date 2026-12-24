use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, SetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_REPARSE_POINT,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SHEmptyRecycleBinW, SHFileOperationW, ShellExecuteW, FO_DELETE,
    SHFILEOPSTRUCTW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::model::DriveInfo;

const DRIVE_FIXED: u32 = 3;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

fn env_path(key: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(key).map(PathBuf::from).unwrap_or(fallback)
}

pub fn user_profile() -> PathBuf {
    env_path("USERPROFILE", PathBuf::from(r"C:\Users\Default"))
}

pub fn local_appdata() -> PathBuf {
    env_path("LOCALAPPDATA", user_profile().join(r"AppData\Local"))
}

pub fn roaming_appdata() -> PathBuf {
    env_path("APPDATA", user_profile().join(r"AppData\Roaming"))
}

pub fn windows_dir() -> PathBuf {
    env_path("WINDIR", PathBuf::from(r"C:\Windows"))
}

pub fn program_data() -> PathBuf {
    env_path("ProgramData", PathBuf::from(r"C:\ProgramData"))
}

pub fn is_reparse(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Online-only OneDrive files take no space here, and touching them downloads them.
pub fn is_cloud_only(meta: &Metadata) -> bool {
    meta.file_attributes() & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE) != 0
}

pub fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Reject traversal and mixed slashes before any allow/deny check.
pub fn normalize_path(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy().replace('/', "\\");
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    for part in text.split('\\') {
        if part == "." || part == ".." {
            return None;
        }
    }
    let normalized = PathBuf::from(text);
    if normalized.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    drive_of(&normalized)?;
    Some(normalized)
}

pub fn is_under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('\\'))
}

pub fn drive_of(path: &Path) -> Option<char> {
    let text = path.to_string_lossy();
    let mut chars = text.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    (chars.next() == Some(':') && letter.is_ascii_alphabetic()).then_some(letter)
}

pub fn drive_root(letter: char) -> PathBuf {
    PathBuf::from(format!(r"{}:\", letter.to_ascii_uppercase()))
}

pub fn on_drive(path: &Path, letter: char) -> bool {
    drive_of(path) == Some(letter.to_ascii_uppercase())
}

fn system_drive() -> char {
    drive_of(&windows_dir()).unwrap_or('C')
}

fn static_cache_roots() -> Vec<PathBuf> {
    let local = local_appdata();
    vec![
        local.join("Temp"),
        local.join(r"pip\Cache"),
        local.join("npm-cache"),
        local.join(r"Yarn\Cache"),
        local.join("pnpm-cache"),
        local.join(r"NuGet\v3-cache"),
        local.join("go-build"),
        local.join("CrashDumps"),
        local.join("D3DSCache"),
        local.join("cursor-compile-cache"),
        local.join(r"Microsoft\Windows\INetCache"),
        local.join(r"Microsoft\Windows\Explorer"),
        local.join(r"Microsoft\Windows\WER"),
        program_data().join(r"Microsoft\Windows\WER"),
    ]
}

fn windows_leftover_roots() -> Vec<PathBuf> {
    let win = windows_dir();
    vec![
        win.join("Temp"),
        win.join(r"SoftwareDistribution\Download"),
        win.join(r"SoftwareDistribution\DeliveryOptimization"),
        win.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache"),
        win.join("Minidump"),
        win.join(r"Logs\CBS"),
        win.join("MEMORY.DMP"),
    ]
}

fn chromium_user_data() -> Vec<PathBuf> {
    let local = local_appdata();
    vec![
        local.join(r"Google\Chrome\User Data"),
        local.join(r"Microsoft\Edge\User Data"),
        local.join(r"BraveSoftware\Brave-Browser\User Data"),
    ]
}

fn is_profile_name(name: &str) -> bool {
    name == "default" || name.starts_with("profile ")
}

fn relative_under(path: &str, root: &str) -> Option<String> {
    if path == root {
        return Some(String::new());
    }
    path.strip_prefix(root).and_then(|rest| rest.strip_prefix('\\')).map(str::to_string)
}

fn is_chromium_clean(path: &str) -> bool {
    for root in chromium_user_data() {
        let Some(rel) = relative_under(path, &lower(&root)) else { continue };
        let mut parts = rel.split('\\');
        let Some(profile) = parts.next() else { return false };
        if !is_profile_name(profile) {
            return false;
        }
        let rest = parts.collect::<Vec<_>>().join("\\");
        if rest.is_empty() {
            return false;
        }
        let cache_dirs = ["cache", "code cache", "gpucache", "shadercache", r"service worker\cachestorage", "session storage", "sessions"];
        if cache_dirs.iter().any(|d| rest == *d || rest.starts_with(&format!(r"{d}\"))) {
            return true;
        }
        let privacy = ["cookies", r"network\cookies", "history", "history-journal", "current session", "last session"];
        return privacy.contains(&rest.as_str());
    }
    false
}

fn is_firefox_clean(path: &str) -> bool {
    let local = lower(&local_appdata().join(r"Mozilla\Firefox\Profiles"));
    let roaming = lower(&roaming_appdata().join(r"Mozilla\Firefox\Profiles"));
    for root in [local, roaming] {
        let Some(rel) = relative_under(path, &root) else { continue };
        let mut parts = rel.split('\\');
        let Some(_profile) = parts.next() else { return false };
        let rest = parts.collect::<Vec<_>>().join("\\");
        if rest == "cache2" || rest.starts_with(r"cache2\") {
            return true;
        }
        let privacy = ["cookies.sqlite", "places.sqlite", "sessionstore.jsonlz4", "sessionstore-backups"];
        return privacy.iter().any(|p| rest == *p || rest.starts_with(&format!(r"{p}\")));
    }
    false
}

/// Caches we may clear inside otherwise protected folders.
pub fn can_clean(path: &Path) -> bool {
    let Some(path) = normalize_path(path) else { return false };
    let p = lower(&path);
    let win = lower(&windows_dir());
    if is_under(&p, &win) {
        return windows_leftover_roots().iter().any(|root| is_under(&p, &lower(root)) || p == lower(root));
    }
    if static_cache_roots().iter().any(|root| is_under(&p, &lower(root))) {
        return true;
    }
    if privacy_clean(&path, &p) {
        return true;
    }
    is_chromium_clean(&p) || is_firefox_clean(&p)
}

fn privacy_clean(path: &Path, p: &str) -> bool {
    let recent = lower(&roaming_appdata().join(r"Microsoft\Windows\Recent"));
    let clipboard = lower(&local_appdata().join(r"Microsoft\Windows\Clipboard"));
    let history = lower(&local_appdata().join(r"Microsoft\Windows\History\History.IE5"));
    if is_under(p, &recent) || is_under(p, &clipboard) || is_under(p, &history) {
        return true;
    }
    crate::privacy::is_activity_cache(path)
}

/// Thumbnail cleanup may touch Explorer, but only files named thumbcache_*.
pub fn explorer_cache_dir() -> PathBuf {
    local_appdata().join(r"Microsoft\Windows\Explorer")
}

/// Whether the user may move or delete this path. Deliberately strict.
pub fn can_modify(path: &Path) -> bool {
    let Some(path) = normalize_path(path) else { return false };
    let Some(letter) = drive_of(&path) else { return false };
    let p = lower(&path);
    let root = format!("{}:\\", letter.to_ascii_lowercase());
    if p == root.trim_end_matches('\\') || p == root || p.starts_with(&format!(r"{}\$", letter.to_ascii_lowercase())) {
        return false;
    }
    let user = lower(&user_profile());
    let local = lower(&local_appdata());
    let roaming = lower(&roaming_appdata());
    let exact = [
        user.clone(),
        format!(r"{user}\appdata"),
        local.clone(),
        format!(r"{user}\appdata\locallow"),
        roaming.clone(),
        format!(r"{user}\onedrive"),
        format!(r"{}:\users", letter.to_ascii_lowercase()),
    ];
    if exact.contains(&p) {
        return false;
    }
    let drive = format!("{}:", letter.to_ascii_lowercase());
    let blocked = [
        format!(r"{drive}\windows"),
        format!(r"{drive}\program files"),
        format!(r"{drive}\program files (x86)"),
        format!(r"{drive}\programdata"),
        format!(r"{drive}\system volume information"),
        format!(r"{drive}\recovery"),
        format!(r"{drive}\documents and settings"),
        format!(r"{drive}\config.msi"),
        format!(r"{drive}\perflogs"),
        format!(r"{drive}\boot"),
        format!(r"{drive}\efi"),
        format!(r"{drive}\xboxgames"),
        format!(r"{drive}\$recycle.bin"),
        format!(r"{drive}\offloaded-from-c"),
        format!(r"{local}\microsoft"),
        format!(r"{local}\packages"),
        format!(r"{local}\programs"),
        format!(r"{local}\docker"),
        format!(r"{roaming}\microsoft"),
        format!(r"{roaming}\spaceshift"),
        format!(r"{roaming}\diskwise"),
    ];
    if blocked.iter().any(|b| is_under(&p, b)) {
        return false;
    }
    let users = format!(r"{drive}\users");
    if is_under(&p, &users) {
        return is_under(&p, &user) && !p.starts_with(&format!(r"{user}\ntuser"));
    }
    // Loose files in a drive root include the page file and boot files.
    let in_root = path.parent().is_some_and(|x| x.parent().is_none());
    if in_root && path.is_file() {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let system_file = ["pagefile.sys", "hiberfil.sys", "swapfile.sys", "bootmgr", "bootnxt"]
            .contains(&name.as_str())
            || name.starts_with("dumpstack");
        return letter != system_drive() && !system_file;
    }
    true
}

pub fn age_cutoff(hours: u64) -> Option<SystemTime> {
    (hours > 0).then(|| SystemTime::now() - Duration::from_secs(hours * 3600))
}

fn too_new(meta: &Metadata, older_than: Option<SystemTime>) -> bool {
    match (older_than, meta.modified()) {
        (Some(cutoff), Ok(modified)) => modified > cutoff,
        _ => false,
    }
}

pub fn folder_size(path: &Path, older_than: Option<SystemTime>) -> u64 {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| !is_reparse(m) && !is_cloud_only(m) && !too_new(m, older_than))
        .map(|m| m.len())
        .sum()
}

pub fn prefix_size(dir: &Path, prefix: &str) -> u64 {
    with_prefix(dir, prefix)
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

pub fn with_prefix(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().to_lowercase().starts_with(prefix))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect()
}

pub fn drive_space(letter: char) -> Option<DriveInfo> {
    let root = wide(format!(r"{letter}:\"));
    let (mut caller, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut caller, &mut total, &mut free) };
    (ok != 0).then(|| DriveInfo { letter, total, used: total.saturating_sub(free), free })
}

/// Fixed drives only: moving apps to a removable drive would break them when it is unplugged.
pub fn list_drives() -> Vec<DriveInfo> {
    ('C'..='Z')
        .filter(|l| unsafe { GetDriveTypeW(wide(format!(r"{l}:\")).as_ptr()) } == DRIVE_FIXED)
        .filter_map(drive_space)
        .collect()
}

#[derive(Default, Debug)]
pub struct Removed {
    pub bytes: u64,
    pub failed: u64,
}

/// Permanently delete, never following links. Counts only what was really removed.
/// Callers outside this crate must go through `job::apply`.
pub(crate) fn remove_tree(path: &Path, older_than: Option<SystemTime>, keep_root: bool) -> Removed {
    let mut out = Removed::default();
    if keep_root {
        match fs::read_dir(path) {
            Ok(rd) => {
                for e in rd.flatten() {
                    remove_inner(&e.path(), older_than, &mut out);
                }
            }
            Err(_) => out.failed += 1,
        }
    } else {
        remove_inner(path, older_than, &mut out);
    }
    out
}

fn remove_inner(path: &Path, older_than: Option<SystemTime>, out: &mut Removed) -> bool {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
        Err(_) => {
            out.failed += 1;
            return false;
        }
    };
    let is_dir = meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
    if meta.file_type().is_symlink() {
        if older_than.is_some() {
            return false;
        }
    } else if is_dir {
        let Ok(rd) = fs::read_dir(path) else {
            out.failed += 1;
            return false;
        };
        let mut empty = true;
        for e in rd {
            match e {
                Ok(e) => empty &= remove_inner(&e.path(), older_than, out),
                Err(_) => empty = false,
            }
        }
        if !empty {
            return false;
        }
        if too_new(&meta, older_than) {
            return false;
        }
    } else if too_new(&meta, older_than) {
        return false;
    }
    let remove = || if is_dir { fs::remove_dir(path) } else { fs::remove_file(path) };
    let result = remove().or_else(|e| {
        if meta.permissions().readonly() {
            unsafe { SetFileAttributesW(wide(path).as_ptr(), FILE_ATTRIBUTE_NORMAL) };
            remove()
        } else {
            Err(e)
        }
    });
    match result {
        Ok(()) => {
            if !is_dir && !meta.file_type().is_symlink() {
                out.bytes += meta.len();
            }
            true
        }
        Err(_) => {
            out.failed += 1;
            false
        }
    }
}

/// Send to the Recycle Bin. Windows asks first if the item is too big for the bin.
pub(crate) fn recycle(path: &Path) -> Result<(), String> {
    const ALLOW_UNDO: u16 = 0x0040;
    const NO_CONFIRMATION: u16 = 0x0010;
    const SILENT: u16 = 0x0004;
    const NO_ERROR_UI: u16 = 0x0400;
    const WANT_NUKE_WARNING: u16 = 0x4000;

    let mut from = wide(path);
    from.push(0);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = ALLOW_UNDO | NO_CONFIRMATION | SILENT | NO_ERROR_UI | WANT_NUKE_WARNING;
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(format!("Windows could not recycle it (code {code}). It may be in use."));
    }
    if op.fAnyOperationsAborted != 0 || fs::symlink_metadata(path).is_ok() {
        return Err("Not everything was recycled. Some files may be in use.".into());
    }
    Ok(())
}

pub(crate) fn empty_recycle_bin(letter: char) -> Result<(), String> {
    let root = wide(format!(r"{}:\", letter.to_ascii_uppercase()));
    let hr = unsafe { SHEmptyRecycleBinW(null_mut(), root.as_ptr(), 0x1 | 0x2 | 0x4) };
    if hr == 0 {
        Ok(())
    } else {
        Err(format!("Windows could not empty the Recycle Bin (0x{hr:08X})."))
    }
}

pub fn dism_cleanup() -> Result<(), String> {
    let out = Command::new("dism")
        .args(["/Online", "/Cleanup-Image", "/StartComponentCleanup"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err("WinSxS cleanup needs administrator rights and can take a long time.".into())
    }
}

pub fn hibernate_off() -> Result<(), String> {
    let out = Command::new("powercfg")
        .args(["/hibernate", "off"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err("Turning off hibernation needs administrator rights.".into())
    }
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn shell_open(verb: &str, file: &str, args: &str) -> Result<(), String> {
    let (v, f, a) = (wide(verb), wide(file), wide(args));
    let args_ptr = if args.is_empty() { null() } else { a.as_ptr() };
    let r = unsafe {
        ShellExecuteW(null_mut(), v.as_ptr(), f.as_ptr(), args_ptr, null(), SW_SHOWNORMAL)
    };
    if r as isize > 32 {
        Ok(())
    } else {
        Err(format!("Windows could not open it (code {}).", r as isize))
    }
}

pub fn now_string() -> String {
    unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_system_and_profile_roots() {
        let user = user_profile();
        for p in [
            PathBuf::from(r"C:\"),
            r"C:\Windows\System32".into(),
            r"C:\Program Files\Git".into(),
            r"C:\ProgramData\x".into(),
            r"C:\Users".into(),
            r"C:\Users\SomeoneElse\Videos".into(),
            r"C:\pagefile.sys".into(),
            r"C:\msys64\..\Windows".into(),
            r"E:\".into(),
            r"E:\Program Files\App".into(),
            r"E:\System Volume Information".into(),
            r"E:\Offloaded-from-C\scoop".into(),
            user.clone(),
            user.join("AppData"),
            local_appdata(),
            local_appdata().join("Microsoft"),
        ] {
            assert!(!can_modify(&p), "{} should be protected", p.display());
        }
        assert!(can_modify(&user.join("scoop")));
        assert!(can_modify(Path::new(r"C:\msys64")));
        assert!(can_modify(Path::new(r"E:\Projects")));
        assert!(can_modify(Path::new(r"E:\movie.mkv")));
        assert!(!can_clean(Path::new(r"C:\Windows\System32")));
        assert!(can_clean(Path::new(r"C:\Windows\Temp")));
        assert!(!can_modify(Path::new(r"C:/Windows/System32")));
        assert!(!can_modify(Path::new(r"C:\Windows\Temp\..\System32")));
        assert!(!can_clean(Path::new(r"C:\Windows\Temp\..\System32")));
        assert!(!can_clean(&local_appdata().join("Microsoft")));
        assert!(!can_clean(&local_appdata().join("Packages")));
        assert!(!can_clean(&local_appdata().join("Programs")));
        assert!(can_clean(&local_appdata().join("Temp")));
        assert!(can_clean(&local_appdata().join(r"Google\Chrome\User Data\Default\Cache")));
        assert!(!can_clean(&local_appdata().join(r"Google\Chrome\User Data\Default\Login Data")));
        assert!(can_clean(Path::new(r"C:/Windows/Temp")));
        assert!(can_clean(&windows_dir().join("Minidump")));
        assert!(can_clean(&windows_dir().join(r"Logs\CBS")));
        assert!(!can_clean(&windows_dir().join("System32")));
        assert!(!can_clean(&windows_dir().join("WinSxS")));
        assert!(can_clean(&roaming_appdata().join(r"Microsoft\Windows\Recent")));
        assert!(can_clean(&local_appdata().join(r"Microsoft\Windows\Clipboard")));
        assert!(can_clean(&local_appdata().join(r"Microsoft\Windows\History\History.IE5")));
        assert!(can_clean(&local_appdata().join(r"ConnectedDevicesPlatform\abc\ActivitiesCache.db")));
        assert!(!can_clean(&local_appdata().join("ConnectedDevicesPlatform")));
        assert!(!can_clean(&local_appdata().join(r"ConnectedDevicesPlatform\Connected Devices Platform certificates.sst")));
        assert!(!can_clean(&roaming_appdata().join("Microsoft")));
    }
}
