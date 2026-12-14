#![cfg_attr(not(windows), allow(dead_code))]
// No console window behind the widget.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod admob;

#[cfg(windows)]
mod app {
    use crate::admob::{self, wide, Earnings, Error};
    use std::{
        mem::{size_of, zeroed},
        ptr::{null, null_mut},
        sync::{
            atomic::{AtomicBool, AtomicI32, Ordering},
            Mutex,
        },
    };
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ},
            SystemInformation::GetLocalTime,
            Threading::CreateMutexW,
        },
        UI::{
            HiDpi::{GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE},
            Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    };

    // Layout is in 96-DPI units; `px` scales it to the real screen.
    const WIDTH: i32 = 540;
    const HEIGHT: i32 = 132;
    const MARGIN: i32 = 24;
    const REFRESH_TIMER: usize = 1;
    const REFRESH_MS: u32 = 15 * 60 * 1000;
    const RETRY_MS: u32 = 60 * 1000;
    const WM_UPDATED: u32 = WM_APP + 1;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "AdMobEarningsWidget";

    const CMD_REFRESH: usize = 1;
    const CMD_SIGN_IN: usize = 2;
    const CMD_SIGN_OUT: usize = 3;
    const CMD_OPEN: usize = 4;
    const CMD_STARTUP: usize = 5;
    const CMD_ERROR: usize = 6;
    const CMD_EXIT: usize = 7;

    #[derive(Clone, Copy, PartialEq)]
    enum Tone {
        Good,
        Warn,
        Idle,
    }

    struct View {
        earnings: Option<Earnings>,
        status: String,
        tone: Tone,
        needs_sign_in: bool,
        error: Option<String>,
    }

    static VIEW: Mutex<View> = Mutex::new(View {
        earnings: None,
        status: String::new(),
        tone: Tone::Idle,
        needs_sign_in: false,
        error: None,
    });
    static BUSY: AtomicBool = AtomicBool::new(false);
    static DPI: AtomicI32 = AtomicI32::new(96);

    fn px(value: i32) -> i32 {
        value * DPI.load(Ordering::Relaxed) / 96
    }

    fn rgb(r: u8, g: u8, b: u8) -> u32 {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }

    /// Fetches (optionally signing in first) on a background thread so the window never freezes.
    fn refresh(hwnd: HWND, sign_in: bool) {
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut view = VIEW.lock().unwrap();
            view.status = if sign_in { "Finish sign-in in your browser" } else { "Updating..." }.into();
            view.tone = Tone::Idle;
        }
        unsafe { InvalidateRect(hwnd, null(), 0) };

        let target = hwnd as usize;
        std::thread::spawn(move || {
            let result = if sign_in { admob::sign_in() } else { Ok(()) }.and_then(|_| admob::fetch());
            let mut view = VIEW.lock().unwrap();
            view.needs_sign_in = false;
            view.error = None;
            match result {
                Ok(earnings) => {
                    let mut now = unsafe { zeroed() };
                    unsafe { GetLocalTime(&mut now) };
                    view.earnings = Some(earnings);
                    view.status = format!("Updated {:02}:{:02}", now.wHour, now.wMinute);
                    view.tone = Tone::Good;
                }
                Err(Error::NoClientFile) => {
                    view.status = "Setup needed: see README".into();
                    view.tone = Tone::Warn;
                }
                Err(Error::SignedOut) => {
                    view.earnings = None;
                    view.needs_sign_in = true;
                    view.status = "Click to sign in".into();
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

    unsafe fn draw_text(hdc: HDC, text: &str, x: i32, y: i32, width: i32, size: i32, bold: bool, color: u32) {
        let weight = if bold { FW_BOLD } else { FW_NORMAL } as i32;
        let font = CreateFontW(
            -px(size), 0, 0, 0, weight, 0, 0, 0,
            DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, wide("Segoe UI").as_ptr(),
        );
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        let text = wide(text);
        let mut rect = RECT { left: px(x), top: px(y), right: px(x + width), bottom: px(y + size + 8) };
        DrawTextW(hdc, text.as_ptr(), -1, &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        SelectObject(hdc, old);
        DeleteObject(font);
    }

    unsafe fn paint(hwnd: HWND) {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let bg = CreateSolidBrush(rgb(31, 36, 44));
        let panel = RECT { left: 0, top: 0, right: px(WIDTH), bottom: px(HEIGHT) };
        FillRect(hdc, &panel, bg);
        DeleteObject(bg);

        let pen = CreatePen(PS_SOLID, 1, rgb(65, 72, 82));
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        RoundRect(hdc, 0, 0, px(WIDTH), px(HEIGHT), px(22), px(22));
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);

        let view = VIEW.lock().unwrap();
        draw_text(hdc, "AdMob Earnings", 22, 13, 200, 17, true, rgb(246, 247, 249));
        let dot = match view.tone {
            Tone::Good => rgb(66, 196, 122),
            Tone::Warn => rgb(240, 180, 60),
            Tone::Idle => rgb(130, 140, 152),
        };
        draw_text(hdc, "●", 275, 16, 14, 10, false, dot);
        draw_text(hdc, &view.status, 291, 15, 200, 12, false, rgb(190, 198, 208));
        draw_text(hdc, "↻", 500, 9, 28, 23, false, rgb(225, 230, 237));

        let labels = ["Today so far", "Yesterday", "This month so far", "Last month"];
        let values = match &view.earnings {
            Some(e) => [&e.today, &e.yesterday, &e.this_month, &e.last_month].map(String::as_str),
            None => ["—"; 4],
        };
        for (i, x) in [22, 153, 284, 415].into_iter().enumerate() {
            draw_text(hdc, labels[i], x, 57, 115, 12, false, rgb(174, 183, 194));
            draw_text(hdc, values[i], x, 81, 115, 20, true, rgb(250, 251, 253));
        }

        let sep_pen = CreatePen(PS_SOLID, 1, rgb(74, 82, 93));
        let old = SelectObject(hdc, sep_pen);
        for x in [140, 271, 402] {
            MoveToEx(hdc, px(x), px(57), null_mut());
            LineTo(hdc, px(x), px(111));
        }
        SelectObject(hdc, old);
        DeleteObject(sep_pen);
        EndPaint(hwnd, &ps);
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
        let (signed_in, has_error) = {
            let view = VIEW.lock().unwrap();
            (view.earnings.is_some(), view.error.is_some())
        };
        let menu = CreatePopupMenu();
        let add = |id: usize, label: &str, flags| {
            AppendMenuW(menu, MF_STRING | flags, id, wide(label).as_ptr());
        };
        add(CMD_REFRESH, "Refresh now", 0);
        if signed_in {
            add(CMD_SIGN_OUT, "Sign out", 0);
        } else {
            add(CMD_SIGN_IN, "Sign in with Google", 0);
        }
        add(CMD_OPEN, "Open AdMob in browser", 0);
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
            CMD_REFRESH => refresh(hwnd, false),
            CMD_SIGN_IN => refresh(hwnd, true),
            CMD_SIGN_OUT => {
                admob::sign_out();
                refresh(hwnd, false);
            }
            CMD_OPEN => {
                let url = wide("https://apps.admob.com/");
                ShellExecuteW(null_mut(), wide("open").as_ptr(), url.as_ptr(), null(), null(), SW_SHOWNORMAL);
            }
            CMD_STARTUP => toggle_startup(),
            CMD_ERROR => {
                let message = VIEW.lock().unwrap().error.clone().unwrap_or_default();
                MessageBoxW(hwnd, wide(&message).as_ptr(), wide("AdMob Earnings").as_ptr(), MB_OK | MB_ICONWARNING);
            }
            CMD_EXIT => {
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                0
            }
            // Stay behind normal windows: this is part of the desktop, not an app.
            WM_WINDOWPOSCHANGING => {
                let position = &mut *(lparam as *mut WINDOWPOS);
                position.hwndInsertAfter = HWND_BOTTOM;
                position.flags &= !SWP_NOZORDER;
                0
            }
            WM_LBUTTONUP => {
                let x = (lparam as u32 & 0xFFFF) as i16 as i32;
                let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                if VIEW.lock().unwrap().needs_sign_in {
                    refresh(hwnd, true);
                } else if x > px(WIDTH - 65) && y < px(52) {
                    refresh(hwnd, false);
                }
                0
            }
            WM_RBUTTONUP => {
                show_menu(hwnd);
                0
            }
            WM_TIMER if wparam == REFRESH_TIMER => {
                refresh(hwnd, false);
                0
            }
            WM_UPDATED => {
                // Retry sooner after a failure (e.g. the network is not up yet right after login).
                let failed = VIEW.lock().unwrap().error.is_some();
                SetTimer(hwnd, REFRESH_TIMER, if failed { RETRY_MS } else { REFRESH_MS }, None);
                InvalidateRect(hwnd, null(), 0);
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
            CreateMutexW(null(), 0, wide("AdMobEarningsWidget.single").as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return;
            }

            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
            DPI.store(GetDpiForSystem() as i32, Ordering::Relaxed);

            let instance = GetModuleHandleW(null());
            let class_name = wide("AdMobEarningsWidget");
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
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                wide("AdMob Earnings").as_ptr(),
                WS_POPUP,
                work.right - px(WIDTH) - px(MARGIN),
                work.top + px(MARGIN),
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
            // Rounded corners that also work on Windows 10. The window owns the region afterwards.
            SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, px(WIDTH) + 1, px(HEIGHT) + 1, px(22), px(22)), 0);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            refresh(hwnd, false);

            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("AdMob Desktop Widget is a Windows-only application. Build it on Windows with: cargo build --release");
}
