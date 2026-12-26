use std::mem::size_of;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use serde::Serialize;
use windows::Win32::Foundation::{
    BOOL, CloseHandle, ERROR_SUCCESS, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    SendInput, ToUnicode, VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN,
    VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10,
    VK_F11, VK_F12, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
    VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetTopWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    IsWindow, IsWindowVisible, PostMessageW, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SPI_GETWORKAREA,
    SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, SystemParametersInfoW,
    WM_CLOSE, WM_NULL, WS_EX_TOOLWINDOW, WindowFromPoint,
};
use windows::core::w;

static SELF_ELEVATED: AtomicBool = AtomicBool::new(false);
static INJECTED_MOUSE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static INJECTED_KEY_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static ORIGIN_INSTANT: OnceLock<Instant> = OnceLock::new();

fn mono_ms() -> u64 {
    ORIGIN_INSTANT
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

pub fn is_self_elevated() -> bool {
    SELF_ELEVATED.load(Ordering::Relaxed)
}

pub fn in_injected_mouse_window() -> bool {
    mono_ms() <= INJECTED_MOUSE_UNTIL_MS.load(Ordering::Acquire)
}

pub fn in_injected_key_window() -> bool {
    mono_ms() <= INJECTED_KEY_UNTIL_MS.load(Ordering::Acquire)
}

pub fn window_rect(hwnd_val: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd_val == 0 {
        return None;
    }
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(HWND(hwnd_val as *mut _), &mut r).is_ok() {
            let w = (r.right - r.left).max(0);
            let h = (r.bottom - r.top).max(0);
            if w > 0 && h > 0 {
                return Some((r.left, r.top, w, h));
            }
        }
        None
    }
}

pub fn init_dpi_and_elevation() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let pid = GetCurrentProcessId();
        SELF_ELEVATED.store(is_pid_elevated(pid), Ordering::SeqCst);
    }
}

pub fn screen_size() -> (i32, i32) {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYSCREEN).max(1);
        (w, h)
    }
}

pub fn work_area_rect() -> (i32, i32, i32, i32) {
    unsafe {
        let mut rc = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut rc as *mut RECT).cast()), Default::default()).is_ok() {
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);
            if w > 100 && h > 100 {
                return (rc.left, rc.top, rc.right, rc.bottom);
            }
        }
        let (sw, sh) = screen_size();
        (0, 0, sw, sh)
    }
}

pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (x, y, w, h)
    }
}

pub fn get_cursor_pos() -> (i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    }
}

fn is_pid_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let ok_tok = OpenProcessToken(hproc, TOKEN_QUERY, &mut token).is_ok();
        let mut elevated = false;
        if ok_tok {
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok_info = GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            elevated = ok_info && elev.TokenIsElevated != 0;
            let _ = CloseHandle(token);
        }
        let _ = CloseHandle(hproc);
        elevated
    }
}

#[allow(dead_code)]
pub fn is_window_elevated(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(hwnd_val as *mut _), Some(&mut pid));
        is_pid_elevated(pid)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub elevated: bool,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut Vec<WindowInfo>);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize]);
    let title_l = title.trim().to_ascii_lowercase();
    if title_l.is_empty() || title_l.contains("fastuia.exe") {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let my_pid = GetCurrentProcessId();
    if pid == my_pid && title_l == "tk" {
        return BOOL(1);
    }
    out.push(WindowInfo {
        hwnd: hwnd.0 as isize,
        pid,
        title,
        elevated: is_pid_elevated(pid),
    });
    BOOL(1)
}

pub fn list_windows() -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = Vec::with_capacity(32);
    unsafe {
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM((&mut out as *mut _) as isize));
    }
    out
}

pub fn top_visible_non_self_hwnd() -> isize {
    unsafe {
        let my_pid = GetCurrentProcessId();
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid != my_pid {
                return fg.0 as isize;
            }
        }
        let mut hwnd = GetTopWindow(None).unwrap_or_default();
        let mut seen = 0;
        while !hwnd.0.is_null() && seen < 256 {
            seen += 1;
            if IsWindowVisible(hwnd).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != my_pid {
                    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                    if (ex & WS_EX_TOOLWINDOW.0 as i32) == 0 && GetWindowTextLengthW(hwnd) > 0 {
                        return hwnd.0 as isize;
                    }
                }
            }
            hwnd = windows::Win32::UI::WindowsAndMessaging::GetWindow(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GW_HWNDNEXT,
            )
            .unwrap_or_default();
        }
        0
    }
}

pub fn find_window_by_title(substr: &str) -> Option<WindowInfo> {
    let needle = substr.to_ascii_lowercase();
    list_windows()
        .into_iter()
        .find(|w| w.title.to_ascii_lowercase().contains(&needle))
}

fn is_window_responsive(hwnd: HWND, timeout_ms: u32) -> bool {
    unsafe {
        if IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        let mut result = 0usize;
        let ret = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            timeout_ms,
            Some(&mut result),
        );
        ret.0 != 0
    }
}

pub fn focus_hwnd(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    unsafe {
        let hwnd = HWND(hwnd_val as *mut _);
        if !IsWindow(hwnd).as_bool() || !is_window_responsive(hwnd, 200) {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return true;
        }
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let attached = if fg_tid != 0
            && fg_tid != cur_tid
            && is_window_responsive(fg, 120)
        {
            AttachThreadInput(cur_tid, fg_tid, true).as_bool()
        } else {
            false
        };
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        if ok && GetForegroundWindow() == hwnd {
            return true;
        }
        // Fallback: Alt-key foreground-lock nudge for newly launched windows
        let alt_pair = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let _ = send_inputs(&alt_pair);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        GetForegroundWindow() == hwnd
    }
}

pub fn close_hwnd(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    unsafe { PostMessageW(HWND(hwnd_val as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() }
}

fn to_abs_coords(x: i32, y: i32) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_screen_rect();
    let nx = (((x - vx) as f64 * 65535.0) / ((vw - 1).max(1) as f64)).round() as i32;
    let ny = (((y - vy) as f64 * 65535.0) / ((vh - 1).max(1) as f64)).round() as i32;
    (nx.clamp(0, 65535), ny.clamp(0, 65535))
}

fn send_inputs(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    let now = mono_ms();
    let has_mouse = inputs.iter().any(|i| i.r#type == INPUT_MOUSE);
    let has_key = inputs.iter().any(|i| i.r#type == INPUT_KEYBOARD);
    if has_mouse {
        INJECTED_MOUSE_UNTIL_MS.store(now + 140, Ordering::Release);
    }
    if has_key {
        INJECTED_KEY_UNTIL_MS.store(now + 140, Ordering::Release);
    }
    let ok = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 };
    let after = mono_ms();
    if has_mouse {
        INJECTED_MOUSE_UNTIL_MS.store(after + 100, Ordering::Release);
    }
    if has_key {
        INJECTED_KEY_UNTIL_MS.store(after + 100, Ordering::Release);
    }
    ok
}

pub fn release_all_modifiers() {
    let mods = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ];
    let batch: Vec<INPUT> = mods
        .iter()
        .map(|&vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
        .collect();
    let _ = send_inputs(&batch);
}

pub fn move_mouse(x: i32, y: i32) -> bool {
    let (dx, dy) = to_abs_coords(x, y);
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[inp])
}

pub fn click_at(x: i32, y: i32, button: &str, count: usize) -> bool {
    let (dx, dy) = to_abs_coords(x, y);
    let (down_flag, up_flag) = match button.to_ascii_lowercase().as_str() {
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    };
    let mut batch = Vec::with_capacity(1 + count * 2);
    batch.push(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    });
    for _ in 0..count {
        batch.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: down_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        batch.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: up_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    send_inputs(&batch)
}

unsafe extern "system" fn find_richedit_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut cls = [0u16; 64];
    let len = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut cls);
    if len > 0 {
        let name = String::from_utf16_lossy(&cls[..len as usize]);
        if name == "RichEditD2DPT" {
            let slot = &mut *(lparam.0 as *mut isize);
            *slot = hwnd.0 as isize;
            return BOOL(0); // stop
        }
    }
    BOOL(1)
}

fn find_foreground_richedit() -> Option<HWND> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !is_window_responsive(fg, 150) {
            return None;
        }
        if !SELF_ELEVATED.load(Ordering::Relaxed) && is_window_elevated(fg.0 as isize) {
            return None;
        }
        let mut found: isize = 0;
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumChildWindows(
            fg,
            Some(find_richedit_cb),
            LPARAM((&mut found as *mut _) as isize),
        );
        if found != 0 {
            Some(HWND(found as *mut _))
        } else {
            None
        }
    }
}

/// Paced Unicode typing via SendInput (zero clipboard clobber).
/// On Win11 Notepad (RichEditD2DPT inside WinUI 3), sends EM_REPLACESEL directly to the
/// visible editor child to avoid the known Win11 KEYEVENTF_UNICODE drop/repeat bug.
/// Defaults to safe pacing (16 UTF-16 units/chunk, 5 ms between chunks, 15 ms after newlines).
/// Pass `fast = true` for unpaced 256-unit bursts.
pub fn type_unicode_opts(text: &str, fast: bool, chunk_size: Option<usize>) -> bool {
    if text.is_empty() {
        return true;
    }
    if !SELF_ELEVATED.load(Ordering::Relaxed) {
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() && is_window_elevated(fg.0 as isize) {
            return false;
        }
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");

    // Win11 Notepad RichEditD2DPT: atomic EM_REPLACESEL (zero clipboard clobber, zero repeats,
    // full CRLF newlines, Ctrl+Z undoable, <1 ms for any string length)
    if !fast {
        if let Some(edit_hwnd) = find_foreground_richedit() {
            const EM_REPLACESEL: u32 = 0x00C2;
            let crlf = normalized.replace('\n', "\r\n");
            let mut wide: Vec<u16> = crlf.encode_utf16().collect();
            wide.push(0);
            let mut result = 0usize;
            let ok = unsafe {
                SendMessageTimeoutW(
                    edit_hwnd,
                    EM_REPLACESEL,
                    WPARAM(1), // allow Ctrl+Z undo
                    LPARAM(wide.as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    Some(&mut result),
                )
                .0 != 0
            };
            if ok {
                return true;
            }
        }
    }

    let max_units = chunk_size
        .unwrap_or(if fast { 256 } else { 16 })
        .clamp(1, 256);
    let chunk_delay = if fast {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_millis(5)
    };
    let nl_delay = if fast {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_millis(15)
    };

    let lines: Vec<&str> = normalized.split('\n').collect();
    for (li, line) in lines.iter().enumerate() {
        let utf16: Vec<u16> = line.encode_utf16().collect();
        for chunk in utf16.chunks(max_units) {
            let mut batch = Vec::with_capacity(chunk.len() * 2);
            for &unit in chunk {
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
            if !send_inputs(&batch) {
                return false;
            }
            if !chunk_delay.is_zero() {
                std::thread::sleep(chunk_delay);
            }
        }
        if li + 1 < lines.len() {
            let enter = [
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_RETURN,
                            wScan: 0,
                            dwFlags: Default::default(),
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_RETURN,
                            wScan: 0,
                            dwFlags: KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
            ];
            if !send_inputs(&enter) {
                return false;
            }
            if !nl_delay.is_zero() {
                std::thread::sleep(nl_delay);
            }
        }
    }
    true
}

pub fn lookup_vk(name: &str) -> Option<VIRTUAL_KEY> {
    let k = name.trim().to_ascii_lowercase();
    let vk = match k.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "alt" | "menu" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "windows" | "super" | "meta" | "lwin" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "space" => VK_SPACE,
        "backspace" | "bksp" | "back" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" => VK_PRIOR,
        "pagedown" | "pgdn" => VK_NEXT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "capslock" | "caps" => VK_CAPITAL,
        "f1" => VK_F1,
        "f2" => VK_F2,
        "f3" => VK_F3,
        "f4" => VK_F4,
        "f5" => VK_F5,
        "f6" => VK_F6,
        "f7" => VK_F7,
        "f8" => VK_F8,
        "f9" => VK_F9,
        "f10" => VK_F10,
        "f11" => VK_F11,
        "f12" => VK_F12,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                VIRTUAL_KEY(b.to_ascii_uppercase() as u16)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

pub fn send_hotkey(keys: &[String]) -> Result<(), String> {
    if keys.is_empty() {
        return Err("empty hotkey".to_string());
    }
    let mut vks = Vec::with_capacity(keys.len());
    for k in keys {
        let vk = lookup_vk(k).ok_or_else(|| format!("unknown key: {k}"))?;
        vks.push(vk);
    }
    let mut batch = Vec::with_capacity(vks.len() * 2);
    for &vk in &vks {
        batch.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    for &vk in vks.iter().rev() {
        batch.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if send_inputs(&batch) {
        Ok(())
    } else {
        Err("SendInput failed".to_string())
    }
}

pub fn set_clipboard_text(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * size_of::<u16>();
    unsafe {
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            return false;
        };
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);

        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok();
        let _ = CloseClipboard();
        ok
    }
}

fn hwnd_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }
}

pub fn window_at_point(x: i32, y: i32) -> (isize, String, [i32; 4], u32) {
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.0.is_null() {
            return (0, String::new(), [0, 0, 0, 0], 0);
        }
        let root = GetAncestor(h, GA_ROOT);
        let target = if root.0.is_null() { h } else { root };
        let mut pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut pid));
        let title = hwnd_title(target);
        let mut r = RECT::default();
        let rect = if GetWindowRect(target, &mut r).is_ok() {
            [r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0)]
        } else {
            [0, 0, 0, 0]
        };
        (target.0 as isize, title, rect, pid)
    }
}

pub fn active_window_title() -> String {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return String::new();
        }
        hwnd_title(fg)
    }
}

pub fn vk_to_char(vk: u32, scan: u32) -> Option<String> {
    let mut ks = [0u8; 256];
    let mut buf = [0u16; 8];
    unsafe {
        if GetKeyboardState(&mut ks).is_err() {
            return None;
        }
        let n = ToUnicode(vk, scan, Some(&ks), &mut buf, 0);
        if n > 0 {
            let s = String::from_utf16_lossy(&buf[..n as usize]);
            if !s.is_empty() && !s.chars().any(|c| c.is_control()) {
                return Some(s);
            }
        }
    }
    None
}

pub fn vk_to_name(vk: u32) -> Option<String> {
    let s = match VIRTUAL_KEY(vk as u16) {
        VK_RETURN => "enter",
        VK_TAB => "tab",
        VK_ESCAPE => "esc",
        VK_SPACE => "space",
        VK_BACK => "backspace",
        VK_DELETE => "delete",
        VK_INSERT => "insert",
        VK_HOME => "home",
        VK_END => "end",
        VK_PRIOR => "pageup",
        VK_NEXT => "pagedown",
        VK_UP => "up",
        VK_DOWN => "down",
        VK_LEFT => "left",
        VK_RIGHT => "right",
        VK_F1 => "f1",
        VK_F2 => "f2",
        VK_F3 => "f3",
        VK_F4 => "f4",
        VK_F5 => "f5",
        VK_F6 => "f6",
        VK_F7 => "f7",
        VK_F8 => "f8",
        VK_F9 => "f9",
        VK_F10 => "f10",
        VK_F11 => "f11",
        VK_F12 => "f12",
        _ => {
            if (0x30..=0x5A).contains(&vk) {
                return Some((vk as u8 as char).to_ascii_lowercase().to_string());
            }
            return None;
        }
    };
    Some(s.to_string())
}

pub fn is_launch_at_startup() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let st = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        );
        if st != ERROR_SUCCESS {
            return false;
        }
        let mut cb = 0u32;
        let q = RegQueryValueExW(hkey, w!("SkyEye"), None, None, None, Some(&mut cb));
        let _ = RegCloseKey(hkey);
        q == ERROR_SUCCESS && cb > 2
    }
}

pub fn set_launch_at_startup(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let st = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if st != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed: {:?}", st));
        }
        let res = if enabled {
            let exe = std::env::current_exe()
                .map(|p| format!("\"{}\"", p.to_string_lossy()))
                .map_err(|e| e.to_string())?;
            let wide: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * size_of::<u16>());
            let s = RegSetValueExW(hkey, w!("SkyEye"), 0, REG_SZ, Some(bytes));
            if s == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed: {:?}", s))
            }
        } else {
            let s = RegDeleteValueW(hkey, w!("SkyEye"));
            if s == ERROR_SUCCESS || s.0 == 2 {
                // ERROR_FILE_NOT_FOUND (2) is fine when already absent
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed: {:?}", s))
            }
        };
        let _ = RegCloseKey(hkey);
        res
    }
}
