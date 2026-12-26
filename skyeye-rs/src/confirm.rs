use std::mem::size_of;
use std::sync::atomic::{AtomicI8, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, HHOOK, KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, SetWindowsHookExW, ShowWindow, TranslateMessage,
    ULW_ALPHA, UnhookWindowsHookEx, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::overlay::{Rgb, TextDraw, blend_px, draw_text_premul};
use crate::win32;

const PILL_W: i32 = 332;
const PILL_H: i32 = 116;

// Decision states: 0 = pending, 1 = approved, -1 = denied
static DECISION: AtomicI8 = AtomicI8::new(0);
static PILL_BOUNDS: std::sync::Mutex<(i32, i32)> = std::sync::Mutex::new((0, 0));

const APPROVE_RECT: (i32, i32, i32, i32) = (14, 72, 164, 102);
const DENY_RECT: (i32, i32, i32, i32) = (176, 72, 318, 102);

unsafe extern "system" fn ll_kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN) {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // Block synthetic/injected keyboard events (LLKHF_INJECTED = 0x10)
        if (info.flags.0 & 0x10) == 0 && !win32::in_injected_key_window() {
            if info.vkCode == 0x0D {
                // Physical Enter -> Approve
                DECISION.store(1, Ordering::SeqCst);
            } else if info.vkCode == 0x1B {
                // Physical Esc -> Deny
                DECISION.store(-1, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_LBUTTONDOWN {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        // Block synthetic/injected mouse clicks (LLMHF_INJECTED = 0x01)
        if (info.flags & 0x01) == 0 && !win32::in_injected_mouse_window() {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                if let Ok(origin) = PILL_BOUNDS.lock() {
                    let lx = pt.x - origin.0;
                    let ly = pt.y - origin.1;
                    if lx >= APPROVE_RECT.0
                        && lx <= APPROVE_RECT.2
                        && ly >= APPROVE_RECT.1
                        && ly <= APPROVE_RECT.3
                    {
                        DECISION.store(1, Ordering::SeqCst);
                    } else if lx >= DENY_RECT.0
                        && lx <= DENY_RECT.2
                        && ly >= DENY_RECT.1
                        && ly <= DENY_RECT.3
                    {
                        DECISION.store(-1, Ordering::SeqCst);
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn fill_rect(buf: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32, rgb: Rgb, a: f32) {
    for y in y0..y1 {
        for x in x0..x1 {
            blend_px(buf, PILL_W, PILL_H, x, y, rgb, a);
        }
    }
}

fn render_confirm_pill(buf: &mut [u8], summary: &str, remain_s: f32, frac: f32) {
    buf.fill(0);

    // Rounded dark glass card
    let bg = Rgb(12.0, 17.0, 26.0);
    let border = Rgb(245.0, 158.0, 11.0);
    for y in 0..PILL_H {
        for x in 0..PILL_W {
            let corner = !(8..PILL_W - 8).contains(&x) && !(8..PILL_H - 8).contains(&y);
            if corner {
                let cx = if x < 8 { 8.0 } else { (PILL_W - 9) as f32 };
                let cy = if y < 8 { 8.0 } else { (PILL_H - 9) as f32 };
                let d = (((x as f32) - cx).powi(2) + ((y as f32) - cy).powi(2)).sqrt();
                if d > 8.5 {
                    continue;
                }
                if d > 6.8 {
                    blend_px(buf, PILL_W, PILL_H, x, y, border, 0.90);
                    continue;
                }
            }
            let is_edge = x <= 1 || x >= PILL_W - 2 || y <= 1 || y >= PILL_H - 2;
            blend_px(
                buf,
                PILL_W,
                PILL_H,
                x,
                y,
                if is_edge { border } else { bg },
                if is_edge { 0.88 } else { 0.94 },
            );
        }
    }

    // Header + countdown
    draw_text_premul(
        buf,
        PILL_W,
        PILL_H,
        TextDraw {
            rect: [14, 10, 210, 20],
            text: "Confirm Action",
            font_px: 14,
            bold: true,
            rgb: Rgb(253.0, 224.0, 71.0),
            alpha: 1.0,
        },
    );
    let timer_str = format!("{:.0}s", remain_s.ceil().max(0.0));
    draw_text_premul(
        buf,
        PILL_W,
        PILL_H,
        TextDraw {
            rect: [PILL_W - 44, 10, 34, 20],
            text: &timer_str,
            font_px: 13,
            bold: true,
            rgb: Rgb(226.0, 232.0, 240.0),
            alpha: 0.9,
        },
    );

    let sum_trim: String = summary.chars().take(42).collect();
    draw_text_premul(
        buf,
        PILL_W,
        PILL_H,
        TextDraw {
            rect: [14, 36, PILL_W - 28, 24],
            text: &sum_trim,
            font_px: 13,
            bold: false,
            rgb: Rgb(235.0, 242.0, 250.0),
            alpha: 0.96,
        },
    );

    fill_rect(
        buf,
        APPROVE_RECT.0,
        APPROVE_RECT.1,
        APPROVE_RECT.2,
        APPROVE_RECT.3,
        Rgb(16.0, 185.0, 129.0),
        0.88,
    );
    draw_text_premul(
        buf,
        PILL_W,
        PILL_H,
        TextDraw {
            rect: [APPROVE_RECT.0 + 22, APPROVE_RECT.1 + 4, 120, 22],
            text: "Approve (Enter)",
            font_px: 13,
            bold: true,
            rgb: Rgb(255.0, 255.0, 255.0),
            alpha: 1.0,
        },
    );

    fill_rect(
        buf,
        DENY_RECT.0,
        DENY_RECT.1,
        DENY_RECT.2,
        DENY_RECT.3,
        Rgb(225.0, 29.0, 72.0),
        0.88,
    );
    draw_text_premul(
        buf,
        PILL_W,
        PILL_H,
        TextDraw {
            rect: [DENY_RECT.0 + 32, DENY_RECT.1 + 4, 100, 22],
            text: "Deny (Esc)",
            font_px: 13,
            bold: true,
            rgb: Rgb(255.0, 255.0, 255.0),
            alpha: 1.0,
        },
    );

    // Countdown progress bar at bottom
    let bar_w = ((PILL_W - 28) as f32 * frac.clamp(0.0, 1.0)).round() as i32;
    fill_rect(buf, 14, PILL_H - 7, PILL_W - 14, PILL_H - 4, Rgb(30.0, 41.0, 59.0), 0.9);
    if bar_w > 0 {
        fill_rect(buf, 14, PILL_H - 7, 14 + bar_w, PILL_H - 4, border, 0.95);
    }
}

/// Show native target-anchored Confirm Pill; fails closed (false) on timeout or synthetic input.
pub fn prompt_confirm(summary: &str, anchor_x: i32, anchor_y: i32, timeout_ms: u64) -> bool {
    let (sw, sh) = win32::screen_size();
    let px = (anchor_x + 18).clamp(12, (sw - PILL_W - 12).max(12));
    let py = if anchor_y + 18 + PILL_H <= sh - 48 {
        (anchor_y + 18).max(12)
    } else {
        (anchor_y - PILL_H - 18).clamp(12, (sh - PILL_H - 12).max(12))
    };

    if let Ok(mut b) = PILL_BOUNDS.lock() {
        *b = (px, py);
    }
    DECISION.store(0, Ordering::SeqCst);

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeConfirmPillV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeConfirm"),
            WS_POPUP,
            px,
            py,
            PILL_W,
            PILL_H,
            None,
            None,
            hinst,
            None,
        ) else {
            return false;
        };

        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let kbd_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_kbd_proc), None, 0).ok();
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0).ok();

        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: PILL_W,
                biHeight: -PILL_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            if let Some(h) = kbd_hook {
                let _ = UnhookWindowsHookEx(h);
            }
            if let Some(h) = mouse_hook {
                let _ = UnhookWindowsHookEx(h);
            }
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return false;
        };
        let old_obj = SelectObject(mem_dc, hbmp);
        let pixels = std::slice::from_raw_parts_mut(
            bits_ptr as *mut u8,
            (PILL_W * PILL_H * 4) as usize,
        );

        let total_dur = Duration::from_millis(timeout_ms.clamp(1000, 30_000));
        let t0 = Instant::now();
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while DECISION.load(Ordering::SeqCst) == 0 && t0.elapsed() < total_dur {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let elapsed = t0.elapsed().as_secs_f32();
            let tot = total_dur.as_secs_f32();
            let remain = (tot - elapsed).max(0.0);
            let frac = (remain / tot).clamp(0.0, 1.0);
            render_confirm_pill(pixels, summary, remain, frac);

            let dst_pos = POINT { x: px, y: py };
            let src_pos = POINT { x: 0, y: 0 };
            let win_size = SIZE {
                cx: PILL_W,
                cy: PILL_H,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst_pos),
                Some(&win_size),
                mem_dc,
                Some(&src_pos),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

            std::thread::sleep(Duration::from_millis(33));
        }

        if let Some(h) = kbd_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = mouse_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
    }

    DECISION.load(Ordering::SeqCst) == 1
}
