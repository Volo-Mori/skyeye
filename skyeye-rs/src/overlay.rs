use std::f32::consts::{PI, TAU};
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP,
    HGDIOBJ, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow,
    TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::win32;

const BASE_W: i32 = 140;
const BASE_H: i32 = 152; // extra room at bottom for 11-cell audio level LED bar

pub const STATE_IDLE: u8 = 0; // watching
pub const STATE_ACTING: u8 = 1;
pub const STATE_PAUSED: u8 = 2;
pub const STATE_SPEAKING: u8 = 3;
pub const STATE_STOPPED: u8 = 4;

pub const STYLES: [&str; 5] = ["jarvis", "arc", "ring", "orb", "off"];
pub const THEMES: [&str; 6] = ["cyber", "crimson", "amber", "emerald", "violet", "mono"];
pub const POSITIONS: [&str; 4] = ["top-right", "top-left", "bottom-right", "bottom-left"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayConfig {
    pub style: String,
    pub theme: String,
    pub accent: Option<String>,
    pub position: String,
    pub scale: f32,
    pub opacity: f32,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            style: "jarvis".to_string(),
            theme: "cyber".to_string(),
            accent: None,
            position: "bottom-right".to_string(),
            scale: 1.0,
            opacity: 1.0,
        }
    }
}

impl OverlayConfig {
    pub fn sanitize(&mut self) {
        self.style = self.style.trim().to_ascii_lowercase();
        if !STYLES.contains(&self.style.as_str()) {
            self.style = "jarvis".to_string();
        }
        self.theme = self.theme.trim().to_ascii_lowercase();
        if !THEMES.contains(&self.theme.as_str()) {
            self.theme = "cyber".to_string();
        }
        self.position = self.position.trim().to_ascii_lowercase();
        if !POSITIONS.contains(&self.position.as_str()) {
            self.position = "bottom-right".to_string();
        }
        if !self.scale.is_finite() {
            self.scale = 1.0;
        }
        self.scale = self.scale.clamp(0.6, 1.5);
        if !self.opacity.is_finite() {
            self.opacity = 1.0;
        }
        self.opacity = self.opacity.clamp(0.2, 1.0);

        if let Some(raw) = self.accent.take() {
            if let Some(norm) = normalize_hex_color(&raw) {
                self.accent = Some(norm);
            }
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OverlayPatch {
    pub style: Option<String>,
    pub theme: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub accent: Option<Option<String>>,
    pub position: Option<String>,
    pub scale: Option<f32>,
    pub opacity: Option<f32>,
}

fn deserialize_double_option<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(de)?))
}

pub fn normalize_hex_color(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_ascii_uppercase()))
}

#[derive(Clone, Copy, Debug)]
struct Rgb(f32, f32, f32);

fn parse_hex_rgb(s: &str) -> Option<Rgb> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32;
    Some(Rgb(r, g, b))
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("SkyEye").join("ui.json")
}

const MAX_UI_JSON_BYTES: u64 = 64 * 1024;

fn load_or_create_config() -> OverlayConfig {
    let path = config_path();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() <= MAX_UI_JSON_BYTES {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(mut cfg) = serde_json::from_str::<OverlayConfig>(&raw) {
                    cfg.sanitize();
                    return cfg;
                }
            }
        }
    }
    let cfg = OverlayConfig::default();
    save_config(&cfg);
    cfg
}

fn save_config(cfg: &OverlayConfig) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[derive(Clone)]
pub struct OverlayHandle {
    state: Arc<AtomicU8>,
    running: Arc<AtomicBool>,
    config: Arc<RwLock<OverlayConfig>>,
    cfg_gen: Arc<AtomicU64>,
    persist: bool,
}

impl OverlayHandle {
    pub fn disabled() -> Self {
        let cfg = load_or_create_config();
        Self {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            running: Arc::new(AtomicBool::new(false)),
            config: Arc::new(RwLock::new(cfg)),
            cfg_gen: Arc::new(AtomicU64::new(1)),
            persist: true,
        }
    }

    pub fn spawn() -> Self {
        let cfg = load_or_create_config();
        let state = Arc::new(AtomicU8::new(STATE_IDLE));
        let running = Arc::new(AtomicBool::new(true));
        let config = Arc::new(RwLock::new(cfg));
        let cfg_gen = Arc::new(AtomicU64::new(1));

        let s = Arc::clone(&state);
        let r = Arc::clone(&running);
        let c = Arc::clone(&config);
        let g = Arc::clone(&cfg_gen);
        let _ = thread::Builder::new()
            .name("skyeye-overlay".to_string())
            .spawn(move || overlay_thread(s, r, c, g));

        Self {
            state,
            running,
            config,
            cfg_gen,
            persist: true,
        }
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

    pub fn get_config(&self) -> OverlayConfig {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    pub fn update_config(&self, patch: OverlayPatch) -> Result<OverlayConfig, String> {
        let mut next = self.get_config();

        if let Some(style) = patch.style {
            let s = style.trim().to_ascii_lowercase();
            if !STYLES.contains(&s.as_str()) {
                return Err(format!("invalid style '{style}' (expected one of: {})", STYLES.join(", ")));
            }
            next.style = s;
        }

        let mut theme_changed = false;
        if let Some(theme) = patch.theme {
            let t = theme.trim().to_ascii_lowercase();
            if !THEMES.contains(&t.as_str()) {
                return Err(format!("invalid theme '{theme}' (expected one of: {})", THEMES.join(", ")));
            }
            next.theme = t;
            theme_changed = true;
        }

        match patch.accent {
            Some(Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    next.accent = None;
                } else if let Some(norm) = normalize_hex_color(trimmed) {
                    next.accent = Some(norm);
                } else {
                    return Err(format!("invalid accent '{raw}' (expected #RRGGBB)"));
                }
            }
            Some(None) => {
                next.accent = None;
            }
            None => {
                // Switching to a preset theme clears any prior custom hex accent unless accent is supplied too.
                if theme_changed {
                    next.accent = None;
                }
            }
        }

        if let Some(pos) = patch.position {
            let p = pos.trim().to_ascii_lowercase();
            if !POSITIONS.contains(&p.as_str()) {
                return Err(format!(
                    "invalid position '{pos}' (expected one of: {})",
                    POSITIONS.join(", ")
                ));
            }
            next.position = p;
        }

        if let Some(scale) = patch.scale {
            if !scale.is_finite() {
                return Err("invalid scale (must be finite number in 0.6..=1.5)".to_string());
            }
            next.scale = scale.clamp(0.6, 1.5);
        }

        if let Some(opacity) = patch.opacity {
            if !opacity.is_finite() {
                return Err("invalid opacity (must be finite number in 0.2..=1.0)".to_string());
            }
            next.opacity = opacity.clamp(0.2, 1.0);
        }

        if let Ok(mut guard) = self.config.write() {
            *guard = next.clone();
        }
        self.cfg_gen.fetch_add(1, Ordering::Release);
        if self.persist {
            save_config(&next);
        }
        Ok(next)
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

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb(
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

fn scale_rgb(c: Rgb, factor: f32) -> Rgb {
    Rgb(
        (c.0 * factor).clamp(0.0, 255.0),
        (c.1 * factor).clamp(0.0, 255.0),
        (c.2 * factor).clamp(0.0, 255.0),
    )
}

fn state_speed(mode: u8) -> f32 {
    match mode {
        STATE_ACTING => 1.65,
        STATE_SPEAKING => 1.95,
        STATE_PAUSED => 0.55,
        STATE_STOPPED => 0.35,
        _ => 0.85,
    }
}

#[derive(Clone, Copy, Debug)]
struct Palette {
    dim: Rgb,
    mid: Rgb,
    core: Rgb,
    speed: f32,
}

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: i32,
    h: i32,
    scale: f32,
}

impl<'a> Canvas<'a> {
    #[inline]
    fn blend(&mut self, x: i32, y: i32, rgb: Rgb, a: f32) {
        blend_px(self.buf, self.w, self.h, x, y, rgb, a);
    }
}

fn theme_palette(theme: &str, accent: Option<Rgb>, mode: u8) -> Palette {
    let speed = state_speed(mode);

    if mode == STATE_PAUSED && theme != "amber" {
        return Palette {
            dim: Rgb(74.0, 50.0, 10.0),    // #4A320A
            mid: Rgb(245.0, 158.0, 11.0),  // #F59E0B
            core: Rgb(254.0, 243.0, 199.0), // #FEF3C7
            speed,
        };
    }
    if mode == STATE_STOPPED && theme != "crimson" {
        return Palette {
            dim: Rgb(79.0, 22.0, 30.0),    // #4F161E
            mid: Rgb(239.0, 68.0, 68.0),   // #EF4444
            core: Rgb(254.0, 226.0, 226.0), // #FEE2E2
            speed,
        };
    }

    if let Some(hex_c) = accent {
        let dim = scale_rgb(hex_c, 0.28);
        let mid = match mode {
            STATE_SPEAKING => lerp_rgb(hex_c, Rgb(255.0, 255.0, 255.0), 0.24),
            STATE_PAUSED | STATE_STOPPED => scale_rgb(hex_c, 0.65),
            _ => hex_c,
        };
        let core = lerp_rgb(hex_c, Rgb(255.0, 255.0, 255.0), 0.82);
        return Palette { dim, mid, core, speed };
    }

    let (dim, mid, core) = match theme {
        "crimson" => match mode {
            STATE_ACTING => (
                Rgb(94.0, 20.0, 16.0),
                Rgb(244.0, 63.0, 94.0),   // crimson
                Rgb(254.0, 240.0, 138.0), // gold core
            ),
            STATE_SPEAKING => (
                Rgb(107.0, 29.0, 20.0),
                Rgb(251.0, 113.0, 133.0),
                Rgb(255.0, 251.0, 235.0),
            ),
            STATE_STOPPED | STATE_PAUSED => (
                Rgb(68.0, 18.0, 26.0),
                Rgb(185.0, 28.0, 28.0),
                Rgb(253.0, 224.0, 71.0),
            ),
            _ => (
                Rgb(74.0, 14.0, 23.0),
                Rgb(225.0, 29.0, 72.0),
                Rgb(253.0, 224.0, 71.0), // red + gold
            ),
        },
        "amber" => match mode {
            STATE_ACTING | STATE_SPEAKING => (
                Rgb(92.0, 52.0, 9.0),
                Rgb(251.0, 191.0, 36.0),
                Rgb(255.0, 251.0, 235.0),
            ),
            STATE_PAUSED => (
                Rgb(63.0, 63.0, 70.0),
                Rgb(161.0, 161.0, 170.0),
                Rgb(244.0, 244.0, 245.0),
            ),
            _ => (
                Rgb(74.0, 42.0, 8.0),
                Rgb(245.0, 158.0, 11.0),
                Rgb(254.0, 243.0, 199.0),
            ),
        },
        "emerald" => match mode {
            STATE_ACTING | STATE_SPEAKING => (
                Rgb(10.0, 74.0, 36.0),
                Rgb(74.0, 222.0, 128.0),
                Rgb(240.0, 253.0, 244.0),
            ),
            _ => (
                Rgb(7.0, 59.0, 30.0),
                Rgb(16.0, 185.0, 129.0),
                Rgb(209.0, 250.0, 229.0),
            ),
        },
        "violet" => match mode {
            STATE_ACTING | STATE_SPEAKING => (
                Rgb(59.0, 7.0, 100.0),
                Rgb(192.0, 132.0, 252.0),
                Rgb(250.0, 232.0, 255.0),
            ),
            _ => (
                Rgb(46.0, 16.0, 101.0),
                Rgb(139.0, 92.0, 246.0),
                Rgb(245.0, 243.0, 255.0),
            ),
        },
        "mono" => match mode {
            STATE_ACTING | STATE_SPEAKING => (
                Rgb(63.0, 63.0, 70.0),
                Rgb(228.0, 228.0, 231.0),
                Rgb(255.0, 255.0, 255.0),
            ),
            _ => (
                Rgb(39.0, 39.0, 42.0),
                Rgb(161.0, 161.0, 170.0),
                Rgb(250.0, 250.0, 250.0),
            ),
        },
        _ => match mode {
            // cyber (default teal/cyan/mint)
            STATE_ACTING => (
                Rgb(9.0, 65.0, 79.0),
                Rgb(34.0, 211.0, 238.0),
                Rgb(240.0, 253.0, 250.0),
            ),
            STATE_SPEAKING => (
                Rgb(10.0, 70.0, 75.0),
                Rgb(45.0, 212.0, 191.0),
                Rgb(255.0, 255.0, 255.0),
            ),
            _ => (
                Rgb(10.0, 59.0, 61.0),
                Rgb(20.0, 184.0, 166.0),
                Rgb(230.0, 255.0, 250.0),
            ),
        },
    };
    Palette { dim, mid, core, speed }
}

/// Premultiplied alpha-over blend onto BGRA buffer
#[inline]
fn blend_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: Rgb, a: f32) {
    if !(0..w).contains(&x) || !(0..h).contains(&y) {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let i = ((y * w + x) * 4) as usize;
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

fn draw_activity_bar(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let n_bar = 11i32;
    let bar_w = n_bar * 8 - 3;
    let start_bx = (BASE_W - bar_w) as f32 * 0.5;
    let by = 140.0f32;
    let y0 = (by * c.scale).floor() as i32;
    let y1 = ((by + 5.0) * c.scale).ceil() as i32;

    for i in 0..n_bar {
        let bx = start_bx + i as f32 * 8.0;
        let center_d = ((i as f32) - (n_bar - 1) as f32 * 0.5).abs() / 5.0;
        let level = match mode {
            STATE_ACTING | STATE_SPEAKING => {
                let amp = (0.45 + 0.55 * (t * pal.speed * 6.0 + i as f32 * 0.85).sin().abs())
                    * (1.0 - center_d * 0.55);
                amp.clamp(0.15, 1.0)
            }
            STATE_PAUSED | STATE_STOPPED => 0.32 * (1.0 - center_d * 0.4),
            _ => (0.22 + 0.18 * (t * 2.1 - center_d * 2.5).sin().abs()).clamp(0.12, 0.55),
        };
        let bar_c = lerp_rgb(pal.dim, if level > 0.72 { pal.core } else { pal.mid }, level);
        let alpha = 0.25 + 0.72 * level;
        let x0 = (bx * c.scale).floor() as i32;
        let x1 = ((bx + 5.0) * c.scale).ceil() as i32;
        for yy in y0..y1 {
            for xx in x0..x1 {
                c.blend(xx, yy, bar_c, alpha);
            }
        }
    }
}

/// Style 1: `jarvis` — 140×152 concentric counter-rotating HUD rings + 17×17 LED dot-matrix sphere + activity bar
fn render_jarvis_hud(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let pulse = 0.88 + 0.12 * (t * pal.speed * 2.2).sin();

    let outer_rot = t * pal.speed * 0.72;
    let inner_rot = -t * pal.speed * 1.15;
    let tick_rot = t * pal.speed * 0.35;
    let glass_bg = scale_rgb(pal.dim, 0.32);

    let ring_max_y = ((136.0 * c.scale).ceil() as i32).min(c.h);
    for y in 0..ring_max_y {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 66.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            if r < 63.0 {
                let edge_fade = ((63.0 - r) / 14.0).clamp(0.0, 1.0);
                c.blend(x, y, glass_bg, edge_fade * 0.28);
            }

            if r < 46.0 {
                let k = 1.0 - r / 46.0;
                c.blend(x, y, pal.mid, k * k * 0.22 * pulse);
            }

            let d_outer = (r - 60.0).abs();
            if d_outer < 2.2 {
                let aa = (1.0 - d_outer / 2.2).clamp(0.0, 1.0);
                let rel = (theta - outer_rot).rem_euclid(TAU);
                let seg = rel % (TAU / 3.0);
                if seg < 1.38 {
                    let seg_edge = (seg.min(1.38 - seg) / 0.14).clamp(0.0, 1.0);
                    c.blend(x, y, pal.mid, aa * seg_edge * 0.90 * pulse);
                }
            }

            let d_mid = (r - 53.5).abs();
            if d_mid < 1.3 {
                let aa = (1.0 - d_mid / 1.3).clamp(0.0, 1.0);
                let rel = (theta - inner_rot).rem_euclid(TAU);
                let dash = rel % (TAU / 12.0);
                if dash < 0.26 {
                    let glow_c = lerp_rgb(pal.mid, pal.core, 0.35);
                    c.blend(x, y, glow_c, aa * 0.72);
                }
            }

            if (47.0..=50.0).contains(&r) {
                let rel = (theta - tick_rot).rem_euclid(TAU);
                let step = TAU / 24.0;
                let nearest = ((rel / step).round() * step) % TAU;
                let d_ang = angle_diff(rel, nearest).abs() * r;
                if d_ang < 0.95 {
                    let aa = (1.0 - d_ang / 0.95).clamp(0.0, 1.0);
                    let major = ((rel / step).round() as i32) % 6 == 0;
                    c.blend(
                        x,
                        y,
                        if major { pal.core } else { pal.mid },
                        aa * if major { 0.85 } else { 0.42 },
                    );
                }
            }

            let d_in = (r - 43.0).abs();
            if d_in < 1.1 {
                let aa = (1.0 - d_in / 1.1).clamp(0.0, 1.0);
                c.blend(x, y, pal.mid, aa * 0.55 * pulse);
            }
        }
    }

    // 17×17 LED dot-matrix sphere
    let grid_n = 17i32;
    let center_i = (grid_n - 1) as f32 * 0.5;
    let cell = 4.6f32;
    let orb_origin_x = cx - center_i * cell;
    let orb_origin_y = cy - center_i * cell;
    let dot_r = 1.65 * c.scale;
    let span = dot_r.ceil() as i32;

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
            let wave = 0.5 + 0.5 * (t * pal.speed * 3.1 - dist * 0.72 + seed * 0.6).sin();
            let energy = ((1.0 - norm * 0.78) * (0.45 + 0.55 * wave) * pulse).clamp(0.0, 1.0);

            let dot_c = if energy > 0.68 {
                lerp_rgb(pal.mid, pal.core, (energy - 0.68) / 0.32)
            } else {
                lerp_rgb(pal.dim, pal.mid, energy / 0.68)
            };
            let dot_a = (0.30 + 0.70 * energy).clamp(0.0, 1.0);

            let px_c = (orb_origin_x + gx as f32 * cell) * c.scale;
            let py_c = (orb_origin_y + gy as f32 * cell) * c.scale;
            let ix = px_c.round() as i32;
            let iy = py_c.round() as i32;
            for dy in -span..=span {
                for dx in -span..=span {
                    let fx = (ix + dx) as f32 + 0.5 - px_c;
                    let fy = (iy + dy) as f32 + 0.5 - py_c;
                    let d = (fx * fx + fy * fy).sqrt();
                    if d < dot_r {
                        let edge = ((dot_r - d) / 0.75).clamp(0.0, 1.0);
                        c.blend(ix + dx, iy + dy, dot_c, dot_a * edge);
                    }
                }
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

/// Style 2: `arc` — Sleek Iron Man / arc-reactor inspired segmented energy core with radial ticks and smooth glow
fn render_arc_reactor(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let pulse = 0.86 + 0.14 * (t * pal.speed * 2.6).sin();
    let coil_rot = t * pal.speed * 0.38;
    let reticle_rot = -t * pal.speed * 0.65;
    let glass_bg = scale_rgb(pal.dim, 0.34);

    let max_y = ((138.0 * c.scale).ceil() as i32).min(c.h);
    for y in 0..max_y {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 66.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            if r < 63.0 {
                let edge_fade = ((63.0 - r) / 10.0).clamp(0.0, 1.0);
                c.blend(x, y, glass_bg, edge_fade * 0.42);
            }

            let d_bevel = (r - 58.5).abs();
            if d_bevel < 2.1 {
                let aa = (1.0 - d_bevel / 2.1).clamp(0.0, 1.0);
                c.blend(x, y, lerp_rgb(pal.dim, pal.mid, 0.55), aa * 0.82);
            }

            if (38.0..=55.0).contains(&r) {
                let rel = (theta - coil_rot).rem_euclid(TAU);
                let step = TAU / 10.0;
                let idx = (rel / step).floor() as i32;
                let local = (rel % step) / step;
                let gap = 0.14;
                if local > gap && local < (1.0 - gap) {
                    let r_aa = ((r - 38.0).min(55.0 - r) / 1.4).clamp(0.0, 1.0);
                    let a_dist = (local - gap).min((1.0 - gap) - local) * step * r;
                    let a_aa = (a_dist / 1.2).clamp(0.0, 1.0);

                    let wave = 0.5 + 0.5 * (t * pal.speed * 3.8 - idx as f32 * (TAU / 10.0)).sin();
                    let coil_c = lerp_rgb(pal.mid, pal.core, 0.25 + 0.60 * wave);
                    let radial_grad = 1.0 - ((r - 46.5).abs() / 9.5) * 0.35;
                    c.blend(
                        x,
                        y,
                        coil_c,
                        r_aa * a_aa * radial_grad * (0.65 + 0.35 * wave) * pulse,
                    );
                }
            }

            if (31.5..=35.5).contains(&r) {
                let rel = (theta - reticle_rot).rem_euclid(TAU);
                let step = TAU / 30.0;
                let nearest = ((rel / step).round() * step) % TAU;
                let d_ang = angle_diff(rel, nearest).abs() * r;
                if d_ang < 0.85 {
                    let aa = (1.0 - d_ang / 0.85).clamp(0.0, 1.0);
                    c.blend(x, y, pal.core, aa * 0.70);
                }
            }

            let poly_mod = 1.0 + 0.06 * (3.0 * (theta + reticle_rot * 0.5)).cos();
            let d_ap = (r - 26.5 * poly_mod).abs();
            if d_ap < 1.8 {
                let aa = (1.0 - d_ap / 1.8).clamp(0.0, 1.0);
                c.blend(x, y, pal.core, aa * 0.92 * pulse);
            }

            if r < 24.5 {
                let k = (1.0 - r / 24.5).clamp(0.0, 1.0);
                let core_glow = lerp_rgb(pal.mid, pal.core, k.powf(0.65));
                let a = (k * k * 0.95 + k * 0.25) * pulse;
                c.blend(x, y, core_glow, a);
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

/// Style 3: `ring` — Minimal ultra-thin neon halo ring that pulses/spins with state
fn render_neon_ring(c: &mut Canvas<'_>, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 76.0f32;
    let breath = 1.0 + 0.035 * (t * pal.speed * 2.4).sin();
    let r_main = 46.0 * breath;
    let r_echo = 37.5 * (2.0 - breath);
    let comet_ang = t * pal.speed * 2.4;

    for y in 0..c.h {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 62.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            let d_main = (r - r_main).abs();
            if d_main < 11.0 {
                let halo = (1.0 - d_main / 11.0).powi(3);
                c.blend(x, y, pal.dim, halo * 0.45);
            }

            if d_main < 1.9 {
                let aa = (1.0 - d_main / 1.9).clamp(0.0, 1.0);
                let behind = (comet_ang - theta).rem_euclid(TAU);
                let tail = if behind < 2.2 {
                    ((2.2 - behind) / 2.2).powf(1.8)
                } else {
                    0.0
                };
                let col = lerp_rgb(pal.mid, pal.core, tail * 0.9);
                c.blend(x, y, col, aa * (0.58 + 0.42 * tail));
            }

            let d_echo = (r - r_echo).abs();
            if d_echo < 1.15 {
                let aa = (1.0 - d_echo / 1.15).clamp(0.0, 1.0);
                let echo_pulse = 0.25 + 0.20 * (t * pal.speed * 2.4 + 1.1).sin();
                c.blend(x, y, pal.mid, aa * echo_pulse);
            }
        }
    }
}

/// Style 4: `orb` — Compact floating plasma orb
fn render_plasma_orb(c: &mut Canvas<'_>, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let bob = (t * pal.speed * 2.0).sin() * 2.6;
    let cy = 76.0f32 + bob;
    let orb_r = 32.0 + 1.4 * (t * pal.speed * 2.9).sin();

    for y in 0..c.h {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > orb_r + 18.0 {
                continue;
            }

            if r > orb_r {
                let k = (1.0 - (r - orb_r) / 18.0).clamp(0.0, 1.0);
                c.blend(x, y, pal.mid, k * k * 0.36);
                continue;
            }

            let norm = r / orb_r;
            let angle = dy.atan2(dx);
            let w1 = (dx * 0.14 + t * pal.speed * 2.3).sin() * (dy * 0.14 - t * pal.speed * 1.7).cos();
            let w2 = (r * 0.22 - t * pal.speed * 3.1 + angle * 2.0).sin();
            let plasma = (0.5 + 0.28 * w1 + 0.22 * w2).clamp(0.0, 1.0);

            let rim = norm.powf(2.4);
            let center_hot = (1.0 - norm).powf(1.6);
            let energy = (plasma * 0.65 + center_hot * 0.55 + rim * 0.35).clamp(0.0, 1.0);

            let color = if energy > 0.62 {
                lerp_rgb(pal.mid, pal.core, (energy - 0.62) / 0.38)
            } else {
                lerp_rgb(pal.dim, pal.mid, energy / 0.62)
            };

            let edge_aa = ((orb_r - r) / 1.5).clamp(0.0, 1.0);
            let alpha = (0.55 + 0.45 * energy) * edge_aa;
            c.blend(x, y, color, alpha);
        }
    }
}

pub fn render_overlay_frame(
    buf: &mut [u8],
    w: i32,
    h: i32,
    cfg: &OverlayConfig,
    mode: u8,
    t: f32,
) {
    buf.fill(0);
    if cfg.style == "off" {
        return;
    }
    let accent = cfg.accent.as_deref().and_then(parse_hex_rgb);
    let pal = theme_palette(&cfg.theme, accent, mode);
    let scale = cfg.scale.clamp(0.6, 1.5);
    let mut c = Canvas { buf, w, h, scale };

    match cfg.style.as_str() {
        "arc" => render_arc_reactor(&mut c, mode, t, pal),
        "ring" => render_neon_ring(&mut c, t, pal),
        "orb" => render_plasma_orb(&mut c, t, pal),
        _ => render_jarvis_hud(&mut c, mode, t, pal),
    }
}

fn compute_position(position: &str, sw: i32, sh: i32, w: i32, h: i32) -> (i32, i32) {
    let margin_x = 28;
    let margin_top = 28;
    let margin_bottom = 56; // clear Windows taskbar
    match position {
        "top-left" => (margin_x, margin_top),
        "top-right" => ((sw - w - margin_x).max(0), margin_top),
        "bottom-left" => (margin_x, (sh - h - margin_bottom).max(0)),
        _ => ((sw - w - margin_x).max(0), (sh - h - margin_bottom).max(0)),
    }
}

unsafe fn create_dib_surface(
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    w: i32,
    h: i32,
) -> Option<(HBITMAP, HGDIOBJ, *mut u8)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        return None;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(hbmp);
        return None;
    }
    let old_obj = SelectObject(mem_dc, hbmp);
    Some((hbmp, old_obj, bits_ptr as *mut u8))
}

fn overlay_thread(
    mode: Arc<AtomicU8>,
    running: Arc<AtomicBool>,
    config: Arc<RwLock<OverlayConfig>>,
    cfg_gen: Arc<AtomicU64>,
) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeHudV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let mut cur_cfg = config.read().map(|c| c.clone()).unwrap_or_default();
        let mut last_gen = cfg_gen.load(Ordering::Acquire);
        let mut cur_w = (BASE_W as f32 * cur_cfg.scale).round().max(32.0) as i32;
        let mut cur_h = (BASE_H as f32 * cur_cfg.scale).round().max(32.0) as i32;

        let (sw, sh) = win32::screen_size();
        let (mut pos_x, mut pos_y) = compute_position(&cur_cfg.position, sw, sh, cur_w, cur_h);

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
            cur_w,
            cur_h,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let mut visible = cur_cfg.style != "off";
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });

        let mem_dc = CreateCompatibleDC(None);
        let Some((mut hbmp, mut old_obj, mut bits_ptr)) = create_dib_surface(mem_dc, cur_w, cur_h)
        else {
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return;
        };

        let mut t = 0.0f32;
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let gen = cfg_gen.load(Ordering::Acquire);
            if gen != last_gen {
                last_gen = gen;
                if let Ok(guard) = config.read() {
                    cur_cfg = guard.clone();
                }
                let next_w = (BASE_W as f32 * cur_cfg.scale).round().max(32.0) as i32;
                let next_h = (BASE_H as f32 * cur_cfg.scale).round().max(32.0) as i32;
                if next_w != cur_w || next_h != cur_h {
                    SelectObject(mem_dc, old_obj);
                    let _ = DeleteObject(hbmp);
                    if let Some((nb, no, np)) = create_dib_surface(mem_dc, next_w, next_h) {
                        hbmp = nb;
                        old_obj = no;
                        bits_ptr = np;
                        cur_w = next_w;
                        cur_h = next_h;
                    } else {
                        break;
                    }
                }
                let (sw, sh) = win32::screen_size();
                (pos_x, pos_y) = compute_position(&cur_cfg.position, sw, sh, cur_w, cur_h);

                let want_visible = cur_cfg.style != "off";
                if want_visible != visible {
                    visible = want_visible;
                    let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                }
            }

            if visible {
                let byte_len = (cur_w * cur_h * 4) as usize;
                let pixels = std::slice::from_raw_parts_mut(bits_ptr, byte_len);
                let cur_mode = mode.load(Ordering::Relaxed);
                render_overlay_frame(pixels, cur_w, cur_h, &cur_cfg, cur_mode, t);

                let dst_pos = POINT { x: pos_x, y: pos_y };
                let src_pos = POINT { x: 0, y: 0 };
                let win_size = SIZE {
                    cx: cur_w,
                    cy: cur_h,
                };
                let const_alpha = (cur_cfg.opacity.clamp(0.2, 1.0) * 255.0).round() as u8;
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: const_alpha,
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
            }

            t += 0.033;
            thread::sleep(Duration::from_millis(33)); // smooth 30 FPS HUD
        }

        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_normalization_works() {
        assert_eq!(normalize_hex_color("#ff00aa"), Some("#FF00AA".to_string()));
        assert_eq!(normalize_hex_color(" 00ffcc "), Some("#00FFCC".to_string()));
        assert_eq!(normalize_hex_color(""), None);
        assert_eq!(normalize_hex_color("#xyz123"), None);
        assert_eq!(normalize_hex_color("#12345"), None);
    }

    #[test]
    fn overlay_patch_validation_and_clamping() {
        let mut cfg = OverlayConfig::default();
        cfg.sanitize();
        assert_eq!(cfg.style, "jarvis");
        assert_eq!(cfg.theme, "cyber");
        assert_eq!(cfg.position, "bottom-right");

        let handle = OverlayHandle {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            running: Arc::new(AtomicBool::new(false)),
            config: Arc::new(RwLock::new(cfg)),
            cfg_gen: Arc::new(AtomicU64::new(1)),
            persist: false,
        };

        let err = handle.update_config(OverlayPatch {
            style: Some("invalid_style".to_string()),
            ..Default::default()
        });
        assert!(err.is_err());

        let ok = handle
            .update_config(OverlayPatch {
                style: Some("ARC".to_string()),
                accent: Some(Some("#ff5500".to_string())),
                scale: Some(2.5),
                opacity: Some(0.05),
                position: Some("top-left".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ok.style, "arc");
        assert_eq!(ok.accent.as_deref(), Some("#FF5500"));
        assert!((ok.scale - 1.5).abs() < 1e-5);
        assert!((ok.opacity - 0.2).abs() < 1e-5);
        assert_eq!(ok.position, "top-left");

        // Switching theme clears custom accent unless accent is explicitly passed
        let ok2 = handle
            .update_config(OverlayPatch {
                theme: Some("crimson".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ok2.theme, "crimson");
        assert_eq!(ok2.accent, None);
    }

    #[test]
    fn all_styles_and_themes_render_cleanly() {
        for scale in [0.6f32, 1.0, 1.5] {
            let w = (BASE_W as f32 * scale).round() as i32;
            let h = (BASE_H as f32 * scale).round() as i32;
            let mut buf = vec![0u8; (w * h * 4) as usize];
            for style in STYLES {
                for theme in THEMES {
                    let cfg = OverlayConfig {
                        style: style.to_string(),
                        theme: theme.to_string(),
                        accent: None,
                        position: "bottom-right".to_string(),
                        scale,
                        opacity: 1.0,
                    };
                    render_overlay_frame(&mut buf, w, h, &cfg, STATE_ACTING, 0.5);
                    let non_zero_alpha = buf.iter().skip(3).step_by(4).filter(|&&a| a > 0).count();
                    if style == "off" {
                        assert_eq!(non_zero_alpha, 0);
                    } else {
                        assert!(
                            non_zero_alpha > 20,
                            "style={style} theme={theme} scale={scale} rendered empty"
                        );
                    }
                }
            }
        }
    }
}
