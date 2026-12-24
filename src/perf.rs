//! Power plans and visual effects.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::null_mut;

use windows_sys::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_GETCLIENTAREAANIMATION,
    SPI_GETUIEFFECTS, SPI_SETCLIENTAREAANIMATION, SPI_SETUIEFFECTS,
};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct PowerPlan {
    pub id: String,
    pub name: String,
    pub active: bool,
}

fn powercfg(args: &[&str]) -> Result<String, String> {
    let out = Command::new("powercfg")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

pub fn power_plans() -> Vec<PowerPlan> {
    let Ok(text) = powercfg(&["/list"]) else { return Vec::new() };
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.split("GUID:").nth(1) else { continue };
        let rest = rest.trim();
        let Some((id, name)) = rest.split_once(' ') else { continue };
        let name = name.trim().trim_start_matches('(').trim_end_matches(')').trim_end_matches('*').trim().trim_end_matches(')').trim();
        out.push(PowerPlan {
            id: id.trim().to_string(),
            name: name.to_string(),
            active: line.contains('*'),
        });
    }
    out
}

pub fn set_power_plan(id: &str) -> Result<(), String> {
    if !power_plans().iter().any(|p| p.id.eq_ignore_ascii_case(id)) {
        return Err("That power plan is not on this PC.".into());
    }
    powercfg(&["/setactive", id]).map(|_| ())
}

fn spi_get(action: u32) -> bool {
    let mut value: i32 = 0;
    let ok = unsafe { SystemParametersInfoW(action, 0, &mut value as *mut i32 as *mut _, 0) };
    ok != 0 && value != 0
}

fn spi_set(action: u32, on: bool) -> Result<(), String> {
    let ok = unsafe {
        SystemParametersInfoW(
            action,
            if on { 1 } else { 0 },
            std::ptr::null_mut(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    };
    if ok == 0 {
        Err("Windows could not change that visual effect.".into())
    } else {
        Ok(())
    }
}

fn transparency() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<u32, _>("EnableTransparency").ok())
        .unwrap_or(1)
        != 0
}

fn set_transparency(on: bool) -> Result<(), String> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", KEY_SET_VALUE)
        .map_err(|e| e.to_string())?
        .0;
    key.set_value("EnableTransparency", &(if on { 1u32 } else { 0u32 })).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualPreset {
    Appearance,
    Performance,
}

pub fn current_effects() -> (bool, bool, bool) {
    (spi_get(SPI_GETUIEFFECTS), spi_get(SPI_GETCLIENTAREAANIMATION), transparency())
}

pub fn apply_visual(preset: VisualPreset) -> Result<(), String> {
    let on = preset == VisualPreset::Appearance;
    spi_set(SPI_SETUIEFFECTS, on)?;
    spi_set(SPI_SETCLIENTAREAANIMATION, on)?;
    set_transparency(on)
}

pub fn parse_visual(id: &str) -> Option<VisualPreset> {
    match id {
        "visual:appearance" => Some(VisualPreset::Appearance),
        "visual:performance" => Some(VisualPreset::Performance),
        _ => None,
    }
}

pub fn clear_clipboard() -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return Err("The clipboard is in use. Close the app that opened it and try again.".into());
        }
        let ok = EmptyClipboard();
        CloseClipboard();
        if ok == 0 {
            Err("Windows could not empty the clipboard.".into())
        } else {
            Ok(())
        }
    }
}
