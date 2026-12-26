use std::f32::consts::{PI, TAU};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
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

const HUD_W: i32 = 140;
const HUD_H: i32 = 152; // extra room at bottom for 11-cell audio level LED bar
const STATE_IDLE: u8 = 0; // watching
const STATE_ACTING: u8 = 1;
const STATE_PAUSED: u8 = 2;
const STATE_SPEAKING: u8 = 3;
const STATE_STOPPED: u8 = 4;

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
            "stopped" => STATE_STOPPED,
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

#[derive(Clone, Copy)]
struct Rgb(f32, f32, f32);

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

/// Palette mirrored directly from overlay.py (dim_dot, mid_glow, bright_core)
fn mode_palette(mode: u8) -> (Rgb, Rgb, Rgb, f32) {
    match mode {
        STATE_ACTING => (
            Rgb(9.0, 65.0, 79.0),     // #09414F
            Rgb(34.0, 211.0, 238.0),  // #22D3EE
            Rgb(240.0, 253.0, 250.0), // #F0FDFA
            1.65,
        ),
        STATE_SPEAKING => (
            Rgb(10.0, 70.0, 75.0),    // #0A464B
            Rgb(45.0, 212.0, 191.0),  // #2DD4BF
            Rgb(255.0, 255.0, 255.0), // #FFFFFF
            1.95,
        ),
        STATE_PAUSED => (
            Rgb(74.0, 50.0, 10.0),    // #4A320A
            Rgb(245.0, 158.0, 11.0),  // #F59E0B
            Rgb(254.0, 243.0, 199.0), // #FEF3C7
            0.55,
        ),
        STATE_STOPPED => (
            Rgb(79.0, 22.0, 30.0),    // #4F161E
            Rgb(239.0, 68.0, 68.0),   // #EF4444
            Rgb(254.0, 226.0, 226.0), // #FEE2E2
            0.35,
        ),
        _ => (
            Rgb(10.0, 59.0, 61.0),    // #0A3B3D (watching)
            Rgb(20.0, 184.0, 166.0),  // #14B8A6
            Rgb(230.0, 255.0, 250.0), // #E6FFFA
            0.85,
        ),
    }
}

/// Premultiplied alpha-over blend onto BGRA buffer
#[inline]
fn blend_px(buf: &mut [u8], x: i32, y: i32, rgb: Rgb, a: f32) {
    if !(0..HUD_W).contains(&x) || !(0..HUD_H).contains(&y) {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let i = ((y * HUD_W + x) * 4) as usize;
    let inv = 1.0 - a;
    let dst_b = buf[i] as f32;
    let dst_g = buf[i + 1] as f32;
    let dst_r = buf[i + 2] as f32;
    let dst_a = buf[i + 3] as f32 / 255.0;

    let out_b = rgb.2 * a + dst_b * inv;
    let out_g = rgb.1 * a + dst_g * inv;
    let out_r = rgb.0 * a + dst_r * inv;
    let out_a = a + dst_a * inv;

    buf[i] = out_b.clamp(0.0, 255.0) as u8;
    buf[i + 1] = out_g.clamp(0.0, 255.0) as u8;
    buf[i + 2] = out_r.clamp(0.0, 255.0) as u8;
    buf[i + 3] = (out_a.clamp(0.0, 1.0) * 255.0) as u8;
}

/// Wrap angle difference to [-PI, PI]
#[inline]
fn angle_diff(a: f32, b: f32) -> f32 {
    let mut d = (a - b) % TAU;
    if d > PI {
        d -= TAU;
    } else if d < -PI {
        d += TAU;
    }
    d
}

/// Anti-aliased radial arc helper
fn render_jarvis_hud(buf: &mut [u8], mode: u8, t: f32) {
    buf.fill(0);
    let (dim_c, mid_c, core_c, speed) = mode_palette(mode);
    let cx = (HUD_W as f32) * 0.5;
    let cy = 68.0f32;
    let pulse = 0.88 + 0.12 * (t * speed * 2.2).sin();

    // 1. Subtle radial ambient backing + concentric anti-aliased HUD rings
    let outer_rot = t * speed * 0.72;
    let inner_rot = -t * speed * 1.15;
    let tick_rot = t * speed * 0.35;

    for y in 0..136 {
        for x in 0..HUD_W {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 66.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            // Soft dark-glass disc glow for crisp contrast on white or dark desktops
            if r < 63.0 {
                let edge_fade = ((63.0 - r) / 14.0).clamp(0.0, 1.0);
                let bg_alpha = edge_fade * 0.28;
                blend_px(buf, x, y, Rgb(3.0, 16.0, 18.0), bg_alpha);
            }

            // Soft core aura bloom
            if r < 46.0 {
                let k = 1.0 - r / 46.0;
                blend_px(buf, x, y, mid_c, k * k * 0.22 * pulse);
            }

            // Outer rotating segmented arc ring (3 bold arcs, radius 60)
            let d_outer = (r - 60.0).abs();
            if d_outer < 2.2 {
                let aa = (1.0 - d_outer / 2.2).clamp(0.0, 1.0);
                let rel = (theta - outer_rot).rem_euclid(TAU);
                let seg = rel % (TAU / 3.0);
                if seg < 1.38 {
                    let seg_edge = (seg.min(1.38 - seg) / 0.14).clamp(0.0, 1.0);
                    blend_px(buf, x, y, mid_c, aa * seg_edge * 0.90 * pulse);
                }
            }

            // Fine concentric dashed ring rotating in reverse (radius 53.5)
            let d_mid = (r - 53.5).abs();
            if d_mid < 1.3 {
                let aa = (1.0 - d_mid / 1.3).clamp(0.0, 1.0);
                let rel = (theta - inner_rot).rem_euclid(TAU);
                let dash = rel % (TAU / 12.0);
                if dash < 0.26 {
                    let glow_c = lerp_rgb(mid_c, core_c, 0.35);
                    blend_px(buf, x, y, glow_c, aa * 0.72);
                }
            }

            // Precision compass tick ring (24 micro-ticks, radius 47..50)
            if (47.0..=50.0).contains(&r) {
                let rel = (theta - tick_rot).rem_euclid(TAU);
                let step = TAU / 24.0;
                let nearest = ((rel / step).round() * step) % TAU;
                let d_ang = angle_diff(rel, nearest).abs() * r;
                if d_ang < 0.95 {
                    let aa = (1.0 - d_ang / 0.95).clamp(0.0, 1.0);
                    let major = ((rel / step).round() as i32) % 6 == 0;
                    blend_px(buf, x, y, if major { core_c } else { mid_c }, aa * if major { 0.85 } else { 0.42 });
                }
            }

            // Inner hairline ring framing the LED sphere (radius 43)
            let d_in = (r - 43.0).abs();
            if d_in < 1.1 {
                let aa = (1.0 - d_in / 1.1).clamp(0.0, 1.0);
                blend_px(buf, x, y, mid_c, aa * 0.55 * pulse);
            }
        }
    }

    // 2. Signature 17×17 JARVIS LED dot-matrix sphere (matching overlay.py silhouette)
    let grid_n = 17i32;
    let center_i = (grid_n - 1) as f32 * 0.5;
    let cell = 4.6f32;
    let orb_origin_x = cx - center_i * cell;
    let orb_origin_y = cy - center_i * cell;

    for gy in 0..grid_n {
        for gx in 0..grid_n {
            let dgx = gx as f32 - center_i;
            let dgy = gy as f32 - center_i;
            let dist = (dgx * dgx + dgy * dgy).sqrt();
            if dist > 8.05 {
                continue;
            }
            let norm = dist / 8.05;
            let seed = ((gx * 37 + gy * 17) as f32 * 0.73).sin();
            let wave = 0.5 + 0.5 * (t * speed * 3.1 - dist * 0.72 + seed * 0.6).sin();
            let energy = ((1.0 - norm * 0.78) * (0.45 + 0.55 * wave) * pulse).clamp(0.0, 1.0);

            let dot_c = if energy > 0.68 {
                lerp_rgb(mid_c, core_c, (energy - 0.68) / 0.32)
            } else {
                lerp_rgb(dim_c, mid_c, energy / 0.68)
            };
            let dot_a = (0.30 + 0.70 * energy).clamp(0.0, 1.0);

            let px = (orb_origin_x + gx as f32 * cell).round() as i32;
            let py = (orb_origin_y + gy as f32 * cell).round() as i32;
            // Crisp 3×3 LED pixel dot with softened corner pixels
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let corner = dx != 0 && dy != 0;
                    blend_px(buf, px + dx, py + dy, dot_c, if corner { dot_a * 0.55 } else { dot_a });
                }
            }
        }
    }

    // 3. Bottom 11-cell LED audio/activity level bar
    let n_bar = 11i32;
    let bar_w = n_bar * 8 - 3;
    let start_bx = (HUD_W - bar_w) / 2;
    let by = 140;
    for i in 0..n_bar {
        let bx = start_bx + i * 8;
        let center_d = ((i as f32) - (n_bar - 1) as f32 * 0.5).abs() / 5.0;
        let level = match mode {
            STATE_ACTING | STATE_SPEAKING => {
                let amp = (0.45 + 0.55 * (t * speed * 6.0 + i as f32 * 0.85).sin().abs()) * (1.0 - center_d * 0.55);
                amp.clamp(0.15, 1.0)
            }
            STATE_PAUSED | STATE_STOPPED => 0.32 * (1.0 - center_d * 0.4),
            _ => (0.22 + 0.18 * (t * 2.1 - center_d * 2.5).sin().abs()).clamp(0.12, 0.55),
        };
        let bar_c = lerp_rgb(dim_c, if level > 0.72 { core_c } else { mid_c }, level);
        for yy in by..(by + 5) {
            for xx in bx..(bx + 5) {
                blend_px(buf, xx, yy, bar_c, 0.25 + 0.72 * level);
            }
        }
    }
}

fn overlay_thread(mode: Arc<AtomicU8>, running: Arc<AtomicBool>) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeJarvisHudV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (sw, sh) = win32::screen_size();
        let pos_x = (sw - HUD_W - 28).max(0);
        let pos_y = (sh - HUD_H - 56).max(0);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeHUD"),
            WS_POPUP,
            pos_x,
            pos_y,
            HUD_W,
            HUD_H,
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
                biWidth: HUD_W,
                biHeight: -HUD_H, // top-down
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
        let byte_len = (HUD_W * HUD_H * 4) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len);

        let mut t = 0.0f32;
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let cur_mode = mode.load(Ordering::Relaxed);
            render_jarvis_hud(pixels, cur_mode, t);

            let dst_pos = POINT { x: pos_x, y: pos_y };
            let src_pos = POINT { x: 0, y: 0 };
            let win_size = SIZE {
                cx: HUD_W,
                cy: HUD_H,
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

            t += 0.033;
            thread::sleep(Duration::from_millis(33)); // smooth 30 FPS JARVIS HUD
        }

        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
    }
}
