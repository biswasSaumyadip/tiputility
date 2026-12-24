//! Load Windows file and drive icons as RGBA pixels for the UI.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Once;

use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows_sys::Win32::Storage::FileSystem::SearchPathW;
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Shell::{ExtractIconExW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, HICON, DI_NORMAL};

use crate::winutil::wide;

const SIZE: i32 = 32;

#[derive(Clone)]
pub struct RgbaIcon {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

fn com_once() {
    thread_local! {
        static ONCE: Once = Once::new();
    }
    ONCE.with(|once| {
        once.call_once(|| unsafe {
            let _ = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        });
    });
}

/// Split a DisplayIcon value into a path and icon index.
pub fn parse_spec(spec: &str) -> Option<(String, i32)> {
    let spec = spec.trim().trim_matches('"');
    if spec.is_empty() {
        return None;
    }
    if let Some((path, index)) = spec.rsplit_once(',') {
        if let Ok(index) = index.trim().parse::<i32>() {
            let path = path.trim().trim_matches('"');
            if !path.is_empty() {
                return Some((path.to_string(), index));
            }
        }
    }
    Some((spec.to_string(), 0))
}

pub fn from_spec(spec: &str) -> Option<RgbaIcon> {
    let (path, index) = parse_spec(spec)?;
    from_file(Path::new(&path), index)
}

/// Best icon for an installed app: DisplayIcon, MSI ProductIcon, uninstall exe, then install folder.
pub fn from_app(display: &str, uninstall: &str, location: Option<&Path>) -> Option<RgbaIcon> {
    from_spec(display)
        .or_else(|| leftover_host(display))
        .or_else(|| msi_product_icon(uninstall).and_then(|spec| from_spec(&spec)))
        .or_else(|| uninstall_exe(uninstall).and_then(|path| from_file(&path, 0)))
        .or_else(|| location.and_then(from_folder))
}

pub fn from_drive(letter: char) -> Option<RgbaIcon> {
    from_shell(&format!(r"{}:\", letter.to_ascii_uppercase()))
}

pub fn from_file(path: &Path, index: i32) -> Option<RgbaIcon> {
    let path = resolve_path(path)?;
    extract_icon(&path, index)
        .or_else(|| (index != 0).then(|| extract_icon(&path, 0)).flatten())
        .or_else(|| from_shell(&path.to_string_lossy()))
}

fn from_shell(path: &str) -> Option<RgbaIcon> {
    com_once();
    let mut info = SHFILEINFOW {
        hIcon: null_mut(),
        iIcon: 0,
        dwAttributes: 0,
        szDisplayName: [0; 260],
        szTypeName: [0; 80],
    };
    let ok = unsafe {
        SHGetFileInfoW(
            wide(path).as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON,
        )
    };
    if ok == 0 || info.hIcon.is_null() {
        return None;
    }
    let image = hicon_rgba(info.hIcon);
    unsafe { DestroyIcon(info.hIcon) };
    image
}

fn extract_icon(path: &Path, index: i32) -> Option<RgbaIcon> {
    let mut large: HICON = null_mut();
    let mut small: HICON = null_mut();
    let n = unsafe { ExtractIconExW(wide(path).as_ptr(), index, &mut large, &mut small, 1) };
    let hicon = if !large.is_null() { large } else { small };
    if n == 0 || hicon.is_null() {
        if !large.is_null() {
            unsafe { DestroyIcon(large) };
        }
        if !small.is_null() {
            unsafe { DestroyIcon(small) };
        }
        return None;
    }
    let image = hicon_rgba(hicon);
    unsafe {
        if !large.is_null() {
            DestroyIcon(large);
        }
        if !small.is_null() {
            DestroyIcon(small);
        }
    }
    image
}

fn hicon_rgba(hicon: HICON) -> Option<RgbaIcon> {
    unsafe {
        let hdc = CreateCompatibleDC(null_mut());
        if hdc.is_null() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        let hbmp = CreateDIBSection(hdc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(hdc);
            return None;
        }
        let old = SelectObject(hdc, hbmp);
        let drawn = DrawIconEx(hdc, 0, 0, hicon, SIZE, SIZE, 0, null_mut(), DI_NORMAL);
        let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
        if drawn != 0 {
            let src = std::slice::from_raw_parts(bits as *const u8, pixels.len());
            for (i, chunk) in src.chunks_exact(4).enumerate() {
                let o = i * 4;
                pixels[o] = chunk[2];
                pixels[o + 1] = chunk[1];
                pixels[o + 2] = chunk[0];
                pixels[o + 3] = chunk[3];
            }
            repair_alpha(&mut pixels);
        }
        SelectObject(hdc, old);
        DeleteObject(hbmp);
        DeleteDC(hdc);
        let visible = pixels.chunks_exact(4).any(|p| p[3] != 0);
        (drawn != 0 && visible).then_some(RgbaIcon {
            width: SIZE as usize,
            height: SIZE as usize,
            pixels,
        })
    }
}

/// Older icons often draw with a zero alpha channel. Treat painted pixels as opaque.
fn repair_alpha(pixels: &mut [u8]) {
    if pixels.chunks_exact(4).any(|p| p[3] != 0) {
        return;
    }
    for pixel in pixels.chunks_exact_mut(4) {
        if pixel[0] | pixel[1] | pixel[2] != 0 {
            pixel[3] = 255;
        }
    }
}

fn resolve_path(path: &Path) -> Option<PathBuf> {
    let raw = expand_env(&path.to_string_lossy());
    let candidate = PathBuf::from(raw.trim().trim_matches('"'));
    if candidate.exists() {
        return Some(candidate);
    }
    let name = candidate.file_name()?.to_string_lossy();
    if candidate.components().count() != 1 {
        return None;
    }
    search_path(&name)
}

fn search_path(name: &str) -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    let n = unsafe {
        SearchPathW(
            null(),
            wide(name).as_ptr(),
            null(),
            buf.len() as u32,
            buf.as_mut_ptr(),
            null_mut(),
        )
    };
    if n == 0 || n as usize >= buf.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..n as usize])))
}

fn expand_env(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push('%');
            out.push_str(after);
            return out;
        };
        let key = &after[..end];
        if key.is_empty() {
            out.push('%');
        } else if let Ok(val) = std::env::var(key) {
            out.push_str(&val);
        } else {
            out.push('%');
            out.push_str(key);
            out.push('%');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn uninstall_exe(uninstall: &str) -> Option<PathBuf> {
    let file = uninstall_file(uninstall)?;
    if file.to_ascii_lowercase().contains("msiexec") {
        return None;
    }
    resolve_path(Path::new(&file))
}

fn uninstall_file(command: &str) -> Option<String> {
    let c = command.trim();
    if c.is_empty() {
        return None;
    }
    let file = if let Some(rest) = c.strip_prefix('"') {
        rest.split_once('"').map(|(f, _)| f).unwrap_or(rest)
    } else {
        let lower = c.to_ascii_lowercase();
        let end = lower
            .match_indices(".exe")
            .map(|(i, _)| i + 4)
            .find(|&e| lower[e..].is_empty() || lower[e..].starts_with(' '));
        match end {
            Some(e) => &c[..e],
            None => c.split_once(' ').map(|(f, _)| f).unwrap_or(c),
        }
    };
    (!file.is_empty()).then(|| file.to_string())
}

fn msi_product_icon(uninstall: &str) -> Option<String> {
    if !uninstall.to_ascii_lowercase().contains("msiexec") {
        return None;
    }
    let guid = product_guid(uninstall)?;
    let packed = squeeze_guid(&guid)?;
    let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
    if let Ok(key) = hk.open_subkey(format!(r"SOFTWARE\Classes\Installer\Products\{packed}")) {
        if let Ok(icon) = key.get_value::<String, _>("ProductIcon") {
            if !icon.trim().is_empty() {
                return Some(icon);
            }
        }
    }
    let props = format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Installer\UserData\S-1-5-18\Products\{packed}\InstallProperties"
    );
    let key = hk.open_subkey(props).ok()?;
    let icon: String = key.get_value("DisplayIcon").ok()?;
    (!icon.trim().is_empty()).then_some(icon)
}

fn product_guid(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let end = text[start..].find('}')? + start;
    Some(text[start..=end].to_string())
}

/// Windows Installer stores product keys as a packed GUID.
fn squeeze_guid(guid: &str) -> Option<String> {
    let hex: String = guid.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    let b = hex.as_bytes();
    let mut out = String::with_capacity(32);
    for i in (0..8).rev() {
        out.push(b[i] as char);
    }
    for i in (8..12).rev() {
        out.push(b[i] as char);
    }
    for i in (12..16).rev() {
        out.push(b[i] as char);
    }
    for i in (16..32).step_by(2) {
        out.push(b[i + 1] as char);
        out.push(b[i] as char);
    }
    Some(out)
}

/// Package Cache installers are often removed after setup. Use the installed program when that happens.
fn leftover_host(display: &str) -> Option<RgbaIcon> {
    let (path, _) = parse_spec(display)?;
    let file = Path::new(&path).file_name()?.to_string_lossy().to_ascii_lowercase();
    if file.starts_with("dotnet-") {
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(key) {
                if let Some(icon) = from_file(&PathBuf::from(root).join(r"dotnet\dotnet.exe"), 0) {
                    return Some(icon);
                }
            }
        }
    }
    if file.starts_with("ssms-setup") {
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            let Some(root) = std::env::var_os(key) else { continue };
            let Ok(entries) = std::fs::read_dir(root) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("microsoft sql server management studio") {
                    let exe = entry.path().join(r"Common7\IDE\Ssms.exe");
                    if let Some(icon) = from_file(&exe, 0) {
                        return Some(icon);
                    }
                }
            }
        }
    }
    None
}

fn from_folder(dir: &Path) -> Option<RgbaIcon> {
    if !dir.is_dir() {
        return None;
    }
    let stem = dir.file_name()?.to_string_lossy();
    for name in [format!("{stem}.exe"), format!("{stem}.ico"), "app.ico".into(), "icon.ico".into()] {
        if let Some(icon) = from_file(&dir.join(name), 0) {
            return Some(icon);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_display_icon_values() {
        assert_eq!(parse_spec(r#""C:\App\app.exe,0""#), Some((r"C:\App\app.exe".into(), 0)));
        assert_eq!(parse_spec(r"C:\App\app.exe,2"), Some((r"C:\App\app.exe".into(), 2)));
        assert_eq!(parse_spec(r#""C:\App\app.exe",1"#), Some((r"C:\App\app.exe".into(), 1)));
        assert_eq!(parse_spec(r"C:\App\icon.ico"), Some((r"C:\App\icon.ico".into(), 0)));
        assert!(parse_spec("").is_none());
    }

    #[test]
    fn packs_installer_guids() {
        assert_eq!(
            squeeze_guid("{4B4BE791-7CB2-414A-9800-2868358F03CA}").as_deref(),
            Some("197EB4B42BC7A4148900828653F830AC")
        );
    }

    #[test]
    fn loads_system_and_drive_icons() {
        assert!(from_spec("msiexec.exe").is_some());
        assert!(from_drive('C').is_some());
    }

    #[test]
    fn loads_msi_product_icon_when_registered() {
        let uninstall = "MsiExec.exe /I{4B4BE791-7CB2-414A-9800-2868358F03CA}";
        if msi_product_icon(uninstall).is_some() {
            assert!(from_app("", uninstall, None).is_some());
        }
    }

    #[test]
    fn loads_dotnet_host_when_package_cache_is_gone() {
        let missing = r"C:\ProgramData\Package Cache\{00000000-0000-0000-0000-000000000000}\dotnet-sdk-8.0.422-win-x64.exe,0";
        if Path::new(r"C:\Program Files\dotnet\dotnet.exe").exists() {
            assert!(from_app(missing, missing, None).is_some());
        }
    }
}
