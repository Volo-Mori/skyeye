use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::win32;

const ORB_SIZE: i32 = 56;
const STATE_IDLE: u8 = 0;
const STATE_ACTING: u8 = 1;
const STATE_PAUSED: u8 = 2;
const STATE_SPEAKING: u8 = 3;

#[derive(Clone)]
pub struct OverlayHandle {
    state: Arc<AtomicU8>,
    running: Arc<AtomicBool>,
}

impl OverlayHandle {
    pub fn disabled() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn spawn() -> Self {
        let state = Arc::new(AtomicU8::new(STATE_IDLE));
        let running = Arc::new(AtomicBool::new(true));
        let s = Arc::clone(&state);
        let r = Arc::clone(&running);
        let _ = thread::Builder::new()
            .name("skyeye-overlay".to_string())
            .spawn(move || overlay_thread(s, r));
        Self { state, running }
    }

    pub fn set_mode(&self, mode: &str) {
        let v = match mode {
            "acting" => STATE_ACTING,
            "paused" => STATE_PAUSED,
            "speaking" => STATE_SPEAKING,
            _ => STATE_IDLE,
        };
        self.state.store(v, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn fill_orb_bgra(buf: &mut [u8], size: i32, mode: u8, phase: f32) {
    let (cr, cg, cb) = match mode {
        STATE_ACTING => (0.0f32, 229.0, 255.0),   // Cyan
        STATE_PAUSED => (255.0, 179.0, 0.0),      // Amber
        STATE_SPEAKING => (52.0, 211.0, 153.0),   // Emerald
        _ => (56.0, 189.0, 248.0),                // Soft sky idle
    };
    let pulse = 0.85 + 0.15 * phase.sin();
    let half = (size as f32) * 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - half;
            let dy = y as f32 + 0.5 - half;
            let dist = (dx * dx + dy * dy).sqrt() / half;
            let alpha = if dist < 0.34 {
                (0.92 * pulse).clamp(0.0, 1.0)
            } else if dist < 0.92 {
                let glow = (1.0 - (dist - 0.34) / 0.58).max(0.0);
                (glow * glow * 0.55 * pulse).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // Premultiplied BGRA
            let i = ((y * size + x) * 4) as usize;
            buf[i] = (cb * alpha) as u8;
            buf[i + 1] = (cg * alpha) as u8;
            buf[i + 2] = (cr * alpha) as u8;
            buf[i + 3] = (255.0 * alpha) as u8;
        }
    }
}

fn overlay_thread(mode: Arc<AtomicU8>, running: Arc<AtomicBool>) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeOverlayOrbV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (sw, sh) = win32::screen_size();
        let pos_x = (sw - ORB_SIZE - 24).max(0);
        let pos_y = (sh - ORB_SIZE - 64).max(0);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeOrb"),
            WS_POPUP,
            pos_x,
            pos_y,
            ORB_SIZE,
            ORB_SIZE,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ORB_SIZE,
                biHeight: -ORB_SIZE, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return;
        }
        let old_obj = SelectObject(mem_dc, hbmp);
        let byte_len = (ORB_SIZE * ORB_SIZE * 4) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len);

        let mut phase = 0.0f32;
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let cur_mode = mode.load(Ordering::Relaxed);
            fill_orb_bgra(pixels, ORB_SIZE, cur_mode, phase);

            let dst_pos = POINT { x: pos_x, y: pos_y };
            let src_pos = POINT { x: 0, y: 0 };
            let win_size = SIZE {
                cx: ORB_SIZE,
                cy: ORB_SIZE,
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

            phase += 0.14;
            thread::sleep(Duration::from_millis(50)); // smooth 20 Hz pulse, ~0% CPU
        }

        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
    }
}
