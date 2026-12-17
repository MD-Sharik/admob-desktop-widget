//! Keeps the widget behind normal windows, yet visible when the user shows the desktop
//! (Win+D, or the corner of the taskbar), which raises the desktop above everything.

use std::{
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};

use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED},
    UI::WindowsAndMessaging::*,
};

use crate::unity::wide;

/// True while the widget is lifted above a shown desktop.
static RAISED: AtomicBool = AtomicBool::new(false);

pub fn raised() -> bool {
    RAISED.load(Ordering::SeqCst)
}

/// The top-level window that holds the desktop icons.
unsafe fn desktop_window() -> HWND {
    let has_icons = |window| !FindWindowExW(window, null_mut(), wide("SHELLDLL_DefView").as_ptr(), null()).is_null();
    let progman = FindWindowW(wide("Progman").as_ptr(), null());
    if has_icons(progman) {
        return progman;
    }
    let mut worker = null_mut();
    loop {
        worker = FindWindowExW(null_mut(), worker, wide("WorkerW").as_ptr(), null());
        if worker.is_null() {
            return progman;
        }
        if has_icons(worker) {
            return worker;
        }
    }
}

unsafe fn covers_screen(window: HWND) -> bool {
    let mut rect: RECT = zeroed();
    GetWindowRect(window, &mut rect);
    rect.left <= 0 && rect.top <= 0 && rect.right >= GetSystemMetrics(SM_CXSCREEN) && rect.bottom >= GetSystemMetrics(SM_CYSCREEN)
}

/// An ordinary window the user can see (not a tooltip, taskbar or hidden store app).
unsafe fn is_app_window(window: HWND) -> bool {
    if IsWindowVisible(window) == 0 || IsIconic(window) != 0 || GetWindowTextLengthW(window) == 0 {
        return false;
    }
    let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
    if style & WS_EX_TOOLWINDOW != 0 || (style & WS_EX_TOPMOST != 0 && !covers_screen(window)) {
        return false;
    }
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(window, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32);
    let mut rect: RECT = zeroed();
    GetWindowRect(window, &mut rect);
    cloaked == 0 && rect.right > rect.left && rect.bottom > rect.top
}

/// Whether the desktop is above every app window in the z-order.
unsafe fn desktop_on_top(desktop: HWND) -> bool {
    let mut window = GetTopWindow(null_mut());
    while !window.is_null() {
        if window == desktop {
            return true;
        }
        if is_app_window(window) {
            return false;
        }
        window = GetWindow(window, GW_HWNDNEXT);
    }
    false
}

/// What has the keyboard focus, as far as the widget cares.
#[derive(PartialEq)]
enum Focus {
    /// The wallpaper or the taskbar (which holds the Show desktop button).
    Desktop,
    /// The widget itself, Start, search or the tray: no reason to move either way.
    Shell,
    /// Anything else: the user is working in an app.
    App,
}

unsafe fn focus() -> Focus {
    let window = GetForegroundWindow();
    if window.is_null() {
        return Focus::Shell; // briefly the case while focus moves between windows
    }
    let mut name = [0u16; 64];
    let length = GetClassNameW(window, name.as_mut_ptr(), name.len() as i32);
    match String::from_utf16_lossy(&name[..length.max(0) as usize]).as_str() {
        "Progman" | "WorkerW" | "Shell_TrayWnd" => Focus::Desktop,
        "UnityAdsEarningsWidget" | "Windows.UI.Core.CoreWindow" | "NotifyIconOverflowWindow" | "#32768" => Focus::Shell,
        _ => Focus::App,
    }
}

/// Called a few times a second: lift the widget when the desktop is shown, drop it when apps return.
/// It never stays lifted while an app has focus, even if that app's window is not detected.
pub unsafe fn keep_visible(hwnd: HWND) {
    let on_top = desktop_on_top(desktop_window());
    let focus = focus();
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    if !raised() && on_top && focus == Focus::Desktop {
        RAISED.store(true, Ordering::SeqCst);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
    } else if raised() && (!on_top || focus == Focus::App) {
        RAISED.store(false, Ordering::SeqCst);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
        SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
    }
}
