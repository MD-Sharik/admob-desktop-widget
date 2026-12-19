#![cfg_attr(not(windows), allow(dead_code))]
// No console window behind the widget.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod unity;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod render;

#[cfg(windows)]
mod app {
    use crate::{
        unity::{self, wide, Earnings, Error},
        desktop,
        render::Canvas,
    };
    use std::{
        mem::{size_of, zeroed},
        ptr::{null, null_mut},
        sync::{
            atomic::{AtomicBool, AtomicI32, Ordering},
            Mutex,
        },
        time::Instant,
    };
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_EXCLUDED_FROM_PEEK},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ},
            Threading::CreateMutexW,
        },
        UI::{
            HiDpi::{GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE},
            Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    };

    // Layout is in 96-DPI units; `px` scales it to the real screen.
    const WIDTH: i32 = 184;
    const HEIGHT: i32 = 38;
    const REFRESH_TIMER: usize = 1;
    const DESKTOP_TIMER: usize = 2;
    const DESKTOP_CHECK_MS: u32 = 200;
    const REFRESH_MS: u32 = 15 * 60 * 1000;
    const RETRY_MS: u32 = 60 * 1000;
    const WM_UPDATED: u32 = WM_APP + 1;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "UnityAdsEarningsWidget";

    const CMD_REFRESH: usize = 1;
    const CMD_SETTINGS: usize = 2;
    const CMD_OPEN: usize = 4;
    const CMD_STARTUP: usize = 5;
    const CMD_ERROR: usize = 6;
    const CMD_EXIT: usize = 7;
    const CMD_HIDE: usize = 8;

    #[derive(Clone, Copy, PartialEq)]
    enum Tone {
        Good,
        Warn,
        Idle,
    }

    struct View {
        earnings: Option<Earnings>,
        /// Empty means "show how long ago the figures were updated".
        status: String,
        updated: Option<Instant>,
        tone: Tone,
        needs_setup: bool,
        error: Option<String>,
    }

    static VIEW: Mutex<View> = Mutex::new(View {
        earnings: None,
        status: String::new(),
        updated: None,
        tone: Tone::Idle,
        needs_setup: false,
        error: None,
    });
    static BUSY: AtomicBool = AtomicBool::new(false);
    static HIDDEN: AtomicBool = AtomicBool::new(false);
    static DPI: AtomicI32 = AtomicI32::new(96);
    fn age_minutes(view: &View) -> u64 {
        view.updated.map_or(0, |at| at.elapsed().as_secs() / 60)
    }

    fn age_text(minutes: u64) -> String {
        match minutes {
            0 => "Updated just now".into(),
            1..=59 => format!("Updated {minutes} min ago"),
            _ => format!("Updated {} h ago", minutes / 60),
        }
    }

    fn px(value: i32) -> i32 {
        value * DPI.load(Ordering::Relaxed) / 96
    }

    /// Presence of this file next to the exe means "numbers are hidden".
    fn hidden_flag() -> Option<std::path::PathBuf> {
        Some(std::env::current_exe().ok()?.parent()?.join("hide_numbers"))
    }

    fn toggle_hidden(hwnd: HWND) {
        let hide = !HIDDEN.load(Ordering::SeqCst);
        HIDDEN.store(hide, Ordering::SeqCst);
        if let Some(path) = hidden_flag() {
            let _ = if hide { std::fs::write(path, b"") } else { std::fs::remove_file(path) };
        }
        render(hwnd);
    }

    /// Fetches on a background thread so the window never freezes.
    fn refresh(hwnd: HWND) {
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut view = VIEW.lock().unwrap();
            view.status = "Updating...".into();
            view.tone = Tone::Idle;
        }
        render(hwnd);

        let target = hwnd as usize;
        std::thread::spawn(move || {
            let result = unity::fetch();
            let mut view = VIEW.lock().unwrap();
            view.needs_setup = false;
            view.error = None;
            match result {
                Ok(earnings) => {
                    view.earnings = Some(earnings);
                    view.updated = Some(Instant::now());
                    view.status.clear();
                    view.tone = Tone::Good;
                }
                Err(Error::NoConfig) => {
                    view.earnings = None;
                    view.needs_setup = true;
                    view.status = "Click to add your Unity key".into();
                    view.tone = Tone::Warn;
                }
                Err(Error::Other(message)) => {
                    view.status = "Failed: right-click for details".into();
                    view.tone = Tone::Warn;
                    view.error = Some(message);
                }
            }
            drop(view);
            BUSY.store(false, Ordering::SeqCst);
            unsafe { PostMessageW(target as HWND, WM_UPDATED, 0, 0) };
        });
    }

    /// Opens the settings file in Notepad, creating it with placeholders first if it is missing.
    fn open_settings() {
        let Ok(path) = unity::config_path() else { return };
        if !path.exists() {
            let _ = std::fs::write(&path, unity::CONFIG_TEMPLATE);
        }
        let file = wide(&format!("\"{}\"", path.display()));
        unsafe {
            ShellExecuteW(null_mut(), wide("open").as_ptr(), wide("notepad.exe").as_ptr(), file.as_ptr(), null(), SW_SHOWNORMAL);
        }
    }

    /// Redraws the whole widget. Call on the UI thread, without holding the VIEW lock.
    fn render(hwnd: HWND) {
        const WHITE: (u8, u8, u8) = (255, 255, 255);
        const MUTED: (u8, u8, u8) = (200, 208, 220);
        const SHADOW: (u8, u8, u8) = (0, 0, 0);
        const TEXT: &str = "Segoe UI";
        const BOLD: &str = "Segoe UI Semibold";

        let mut canvas = Canvas::new(WIDTH, HEIGHT, DPI.load(Ordering::Relaxed));
        // A very faint tint (the last number, 0-255); the text stays solid.
        canvas.fill(0, 0, WIDTH, HEIGHT, (0, 0, 0), 40);

        let hidden = HIDDEN.load(Ordering::SeqCst);
        let view = VIEW.lock().unwrap();

        // A small square in the top-right corner: green when fresh, amber on a problem.
        let dot = match view.tone {
            Tone::Good => (52, 211, 120),
            Tone::Warn => (251, 191, 36),
            Tone::Idle => (110, 118, 130),
        };
        canvas.fill(WIDTH - 9, 5, 4, 4, dot, 255);

        let values = match &view.earnings {
            Some(_) if hidden => ["\u{2022}\u{2022}\u{2022}\u{2022}"; 2],
            Some(e) => [e.today.as_str(), e.this_month.as_str()],
            None => ["\u{2014}"; 2],
        };
        for (i, label) in ["Today", "This month"].into_iter().enumerate() {
            let x = 10 + i as i32 * 86;
            // Long amounts (US$1,234.56) step down in size instead of being cut off.
            let size = match values[i].chars().count() {
                0..=8 => 15,
                9..=10 => 13,
                _ => 11,
            };
            // A one-pixel dark copy underneath keeps the text readable on any wallpaper.
            canvas.text(label, x + 1, 12, 80, 10, 400, TEXT, SHADOW);
            canvas.text(label, x, 11, 80, 10, 400, TEXT, MUTED);
            canvas.text(values[i], x + 1, 27, 80, size, 600, BOLD, SHADOW);
            canvas.text(values[i], x, 26, 80, size, 600, BOLD, WHITE);
        }
        drop(view);
        canvas.present(hwnd);
    }

    fn starts_with_windows() -> bool {
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(RUN_KEY).as_ptr(),
                wide(RUN_VALUE).as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                null_mut(),
            ) == 0
        }
    }

    fn toggle_startup() {
        let (key, name) = (wide(RUN_KEY), wide(RUN_VALUE));
        unsafe {
            if starts_with_windows() {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
            } else if let Ok(exe) = std::env::current_exe() {
                let command = wide(&format!("\"{}\"", exe.display()));
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                );
            }
        }
    }

    unsafe fn show_menu(hwnd: HWND) {
        let (has_error, status) = {
            let view = VIEW.lock().unwrap();
            let status = if view.status.is_empty() { age_text(age_minutes(&view)) } else { view.status.clone() };
            (view.error.is_some(), status)
        };
        let menu = CreatePopupMenu();
        let add = |id: usize, label: &str, flags| {
            AppendMenuW(menu, MF_STRING | flags, id, wide(label).as_ptr());
        };
        add(0, &status, MF_GRAYED);
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(CMD_REFRESH, "Refresh now", 0);
        add(CMD_HIDE, "Hide numbers", if HIDDEN.load(Ordering::SeqCst) { MF_CHECKED } else { 0 });
        add(CMD_OPEN, "Open Unity dashboard in browser", 0);
        add(CMD_SETTINGS, "Open settings file", 0);
        if has_error {
            add(CMD_ERROR, "Show last error", 0);
        }
        add(CMD_STARTUP, "Start with Windows", if starts_with_windows() { MF_CHECKED } else { 0 });
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(CMD_EXIT, "Exit", 0);

        let mut at: POINT = zeroed();
        GetCursorPos(&mut at);
        SetForegroundWindow(hwnd); // lets the menu close when clicking elsewhere
        let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, hwnd, null());
        DestroyMenu(menu);

        match choice as usize {
            CMD_REFRESH => refresh(hwnd),
            CMD_SETTINGS => open_settings(),
            CMD_OPEN => {
                let url = wide("https://cloud.unity.com/monetization");
                ShellExecuteW(null_mut(), wide("open").as_ptr(), url.as_ptr(), null(), null(), SW_SHOWNORMAL);
            }
            CMD_STARTUP => toggle_startup(),
            CMD_HIDE => toggle_hidden(hwnd),
            CMD_ERROR => {
                let message = VIEW.lock().unwrap().error.clone().unwrap_or_default();
                MessageBoxW(hwnd, wide(&message).as_ptr(), wide("Unity Ads Earnings").as_ptr(), MB_OK | MB_ICONWARNING);
            }
            CMD_EXIT => {
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            // Stay behind normal windows: this is part of the desktop, not an app.
            WM_WINDOWPOSCHANGING if !desktop::raised() => {
                let position = &mut *(lparam as *mut WINDOWPOS);
                position.hwndInsertAfter = HWND_BOTTOM;
                position.flags &= !SWP_NOZORDER;
                0
            }
            WM_LBUTTONUP => {
                let x = (lparam as u32 & 0xFFFF) as i16 as i32;
                let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                if VIEW.lock().unwrap().needs_setup {
                    open_settings();
                } else if x >= px(WIDTH - 20) && y < px(18) {
                    refresh(hwnd);
                } else {
                    toggle_hidden(hwnd);
                }
                0
            }
            WM_RBUTTONUP => {
                show_menu(hwnd);
                0
            }
            WM_TIMER if wparam == DESKTOP_TIMER => {
                desktop::keep_visible(hwnd);
                0
            }
            WM_TIMER if wparam == REFRESH_TIMER => {
                refresh(hwnd);
                0
            }
            WM_UPDATED => {
                // Retry sooner after a failure (e.g. the network is not up yet right after login).
                let failed = VIEW.lock().unwrap().error.is_some();
                SetTimer(hwnd, REFRESH_TIMER, if failed { RETRY_MS } else { REFRESH_MS }, None);
                render(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn run() {
        unsafe {
            // Only one copy, even if it is started by hand while already running.
            CreateMutexW(null(), 0, wide("UnityAdsEarningsWidget.single").as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return;
            }

            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
            DPI.store(GetDpiForSystem() as i32, Ordering::Relaxed);

            let instance = GetModuleHandleW(null());
            let class_name = wide("UnityAdsEarningsWidget");
            let mut wc: WNDCLASSW = zeroed();
            wc.style = CS_HREDRAW | CS_VREDRAW;
            wc.lpfnWndProc = Some(window_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class_name.as_ptr();
            wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            RegisterClassW(&wc);

            let mut work: RECT = zeroed();
            SystemParametersInfoW(SPI_GETWORKAREA, size_of::<RECT>() as u32, (&mut work as *mut RECT).cast(), 0);
            // Owned by the desktop, so "Show desktop" (Win+D) does not hide it.
            let desktop = FindWindowW(wide("Progman").as_ptr(), null());
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class_name.as_ptr(),
                wide("Unity Ads Earnings").as_ptr(),
                WS_POPUP,
                work.right - px(WIDTH),
                work.top,
                px(WIDTH),
                px(HEIGHT),
                desktop,
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return;
            }
            // Hovering the taskbar corner ("peek") should not fade the widget out either.
            let exclude: i32 = 1;
            DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK as u32, (&exclude as *const i32).cast(), 4);
            HIDDEN.store(hidden_flag().is_some_and(|path| path.exists()), Ordering::SeqCst);
            render(hwnd);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            refresh(hwnd);
            SetTimer(hwnd, DESKTOP_TIMER, DESKTOP_CHECK_MS, None);

            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// `unity-ads-widget.exe --check` prints one fetch result instead of opening the widget.
#[cfg(windows)]
fn check() {
    match unity::fetch() {
        Ok(e) => println!("OK  today so far: {}   this month so far: {}", e.today, e.this_month),
        Err(unity::Error::NoConfig) => println!("Not set up: put your Organization ID and API key in {}", unity::CONFIG_FILE),
        Err(unity::Error::Other(message)) => println!("FAILED  {message}"),
    }
}

#[cfg(windows)]
fn main() {
    if std::env::args().any(|arg| arg == "--check") {
        check();
    } else {
        app::run();
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Unity Ads Widget is a Windows-only application. Build it on Windows with: cargo build --release");
}
