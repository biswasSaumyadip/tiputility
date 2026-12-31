//! Tray icon and a balloon when a drive is low on space.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadIconW, RegisterClassW,
    TranslateMessage, HICON, HWND_MESSAGE, IDI_APPLICATION, MSG, WM_APP, WNDCLASSW,
};
use windows_sys::core::PCWSTR;

use crate::winutil::wide;

const APP_ICON: PCWSTR = 1 as _;

static STARTED: AtomicBool = AtomicBool::new(false);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
const TRAY_MSG: u32 = WM_APP + 21;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

fn app_icon() -> HICON {
    unsafe {
        let icon = LoadIconW(GetModuleHandleW(std::ptr::null()), APP_ICON);
        if icon.is_null() {
            LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
        } else {
            icon
        }
    }
}

fn notify(info: Option<&str>) {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = TRAY_HWND.load(Ordering::SeqCst) as HWND;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        data.uCallbackMessage = TRAY_MSG;
        data.hIcon = app_icon();
        let tip = wide("DiskWise");
        for (i, c) in tip.iter().take(data.szTip.len() - 1).enumerate() {
            data.szTip[i] = *c;
        }
        if let Some(text) = info {
            data.uFlags |= NIF_INFO;
            let title = wide("DiskWise");
            let body = wide(text);
            for (i, c) in title.iter().take(data.szInfoTitle.len() - 1).enumerate() {
                data.szInfoTitle[i] = *c;
            }
            for (i, c) in body.iter().take(data.szInfo.len() - 1).enumerate() {
                data.szInfo[i] = *c;
            }
        }
        let _ = Shell_NotifyIconW(if info.is_some() { windows_sys::Win32::UI::Shell::NIM_MODIFY } else { NIM_ADD }, &data);
    }
}

pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(|| unsafe {
        let class = wide("DiskWiseTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(std::ptr::null()),
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            wc.hInstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        TRAY_HWND.store(hwnd as isize, Ordering::SeqCst);
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        data.uCallbackMessage = TRAY_MSG;
        data.hIcon = app_icon();
        let tip = wide("DiskWise");
        for (i, c) in tip.iter().take(data.szTip.len() - 1).enumerate() {
            data.szTip[i] = *c;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    });
}

pub fn balloon(text: &str) {
    notify(Some(text));
}
