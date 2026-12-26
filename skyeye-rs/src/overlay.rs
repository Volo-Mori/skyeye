use std::collections::{BTreeMap, VecDeque};
use std::f32::consts::{PI, TAU};
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, DrawTextW, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HBITMAP, HGDIOBJ, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_CAPTURECHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::win32;

const BASE_W: i32 = 140;
const BASE_H: i32 = 152; // extra room at bottom for 11-cell audio level LED bar
const MAX_UI_JSON_BYTES: u64 = 64 * 1024;
const MAX_PRESETS: usize = 24;
const FLASH_DURATION_S: f32 = 0.55;

pub const STATE_IDLE: u8 = 0; // watching
pub const STATE_ACTING: u8 = 1;
pub const STATE_PAUSED: u8 = 2;
pub const STATE_SPEAKING: u8 = 3;
pub const STATE_STOPPED: u8 = 4;

pub const STYLES: [&str; 8] = [
    "jarvis", "arc", "ring", "orb", "radar", "matrix", "waveform", "off",
];
pub const THEMES: [&str; 6] = ["cyber", "crimson", "amber", "emerald", "violet", "mono"];
pub const REACTIVE_PRESETS: [&str; 5] = ["theme", "combat", "stealth", "overdrive", "rainbow"];
pub const POSITIONS: [&str; 6] = [
    "top-right",
    "top-left",
    "top-center",
    "bottom-right",
    "bottom-left",
    "bottom-center",
];
pub const FPS_OPTIONS: [u32; 3] = [15, 30, 60];
pub const POLICY_MODES: [&str; 3] = ["auto", "guide", "confirm"];

pub fn normalize_policy_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some("auto"),
        "guide" | "dry_run" => Some("guide"),
        "confirm" => Some("confirm"),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StateColors {
    pub idle: Option<String>,
    pub acting: Option<String>,
    pub speaking: Option<String>,
    pub paused: Option<String>,
    pub stopped: Option<String>,
}

impl StateColors {
    pub fn sanitize(&mut self) {
        for slot in [
            &mut self.idle,
            &mut self.acting,
            &mut self.speaking,
            &mut self.paused,
            &mut self.stopped,
        ] {
            if let Some(raw) = slot.take() {
                if let Some(norm) = normalize_hex_color(&raw) {
                    *slot = Some(norm);
                }
            }
        }
    }

    fn for_mode(&self, mode: u8) -> Option<&str> {
        match mode {
            STATE_ACTING => self.acting.as_deref(),
            STATE_SPEAKING => self.speaking.as_deref(),
            STATE_PAUSED => self.paused.as_deref(),
            STATE_STOPPED => self.stopped.as_deref(),
            _ => self.idle.as_deref(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct StateColorsPatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub idle: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub acting: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub speaking: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub paused: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub stopped: Option<Option<String>>,
}

/// Visual profile stored inside `presets` (all knobs except `presets` itself).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayProfile {
    pub style: String,
    pub theme: String,
    pub accent: Option<String>,
    pub reactive_preset: String,
    pub state_colors: StateColors,
    pub position: String,
    pub margin_x: i32,
    pub margin_y: i32,
    pub scale: f32,
    pub opacity: f32,
    pub idle_dim: f32,
    pub fps: u32,
    pub speed: f32,
    pub acting_speed_boost: f32,
    pub glow: f32,
    pub breathing: bool,
    pub show_ticks: bool,
    pub show_bar: bool,
    pub rgb_cycle: bool,
    pub action_flash: bool,
    pub backdrop: bool,
    pub click_rings: bool,
    pub physical_takeover: bool,
    pub policy_mode: String,
    pub confirm_high_impact: bool,
    pub never_ask_approval: bool,
    pub free_move: bool,
    pub pos_x: Option<i32>,
    pub pos_y: Option<i32>,
    pub physics: bool,
    pub bounciness: f32,
    pub friction: f32,
    pub gravity: f32,
}

impl Default for OverlayProfile {
    fn default() -> Self {
        Self {
            style: "jarvis".to_string(),
            theme: "cyber".to_string(),
            accent: None,
            reactive_preset: "theme".to_string(),
            state_colors: StateColors::default(),
            position: "bottom-right".to_string(),
            margin_x: 28,
            margin_y: 56,
            scale: 1.0,
            opacity: 1.0,
            idle_dim: 0.90,
            fps: 30,
            speed: 1.0,
            acting_speed_boost: 2.5,
            glow: 1.0,
            breathing: true,
            show_ticks: true,
            show_bar: true,
            rgb_cycle: false,
            action_flash: true,
            backdrop: true,
            click_rings: true,
            physical_takeover: true,
            policy_mode: "auto".to_string(),
            confirm_high_impact: false,
            never_ask_approval: true,
            free_move: true,
            pos_x: None,
            pos_y: None,
            physics: true,
            bounciness: 0.78,
            friction: 0.985,
            gravity: 0.0,
        }
    }
}

impl OverlayProfile {
    pub fn sanitize(&mut self) {
        self.style = self.style.trim().to_ascii_lowercase();
        if !STYLES.contains(&self.style.as_str()) {
            self.style = "jarvis".to_string();
        }
        self.theme = self.theme.trim().to_ascii_lowercase();
        if !THEMES.contains(&self.theme.as_str()) {
            self.theme = "cyber".to_string();
        }
        self.reactive_preset = self.reactive_preset.trim().to_ascii_lowercase();
        if !REACTIVE_PRESETS.contains(&self.reactive_preset.as_str()) {
            self.reactive_preset = "theme".to_string();
        }
        self.position = self.position.trim().to_ascii_lowercase();
        if !POSITIONS.contains(&self.position.as_str()) {
            self.position = "bottom-right".to_string();
        }
        self.margin_x = self.margin_x.clamp(0, 200);
        self.margin_y = self.margin_y.clamp(0, 200);

        if !self.scale.is_finite() {
            self.scale = 1.0;
        }
        self.scale = self.scale.clamp(0.6, 1.5);
        if !self.opacity.is_finite() {
            self.opacity = 1.0;
        }
        self.opacity = self.opacity.clamp(0.2, 1.0);
        if !self.idle_dim.is_finite() {
            self.idle_dim = 0.90;
        }
        self.idle_dim = self.idle_dim.clamp(0.1, 1.0);
        self.policy_mode = normalize_policy_mode(&self.policy_mode)
            .unwrap_or("auto")
            .to_string();
        if !FPS_OPTIONS.contains(&self.fps) {
            self.fps = 30;
        }
        if !self.speed.is_finite() {
            self.speed = 1.0;
        }
        self.speed = self.speed.clamp(0.2, 3.0);
        if !self.acting_speed_boost.is_finite() {
            self.acting_speed_boost = 2.5;
        }
        self.acting_speed_boost = self.acting_speed_boost.clamp(1.0, 5.0);
        if !self.glow.is_finite() {
            self.glow = 1.0;
        }
        self.glow = self.glow.clamp(0.0, 2.0);
        if !self.bounciness.is_finite() {
            self.bounciness = 0.78;
        }
        self.bounciness = self.bounciness.clamp(0.3, 0.95);
        if !self.friction.is_finite() {
            self.friction = 0.985;
        }
        self.friction = self.friction.clamp(0.92, 0.995);
        if !self.gravity.is_finite() {
            self.gravity = 0.0;
        }
        self.gravity = self.gravity.clamp(0.0, 2.0);

        if let Some(raw) = self.accent.take() {
            if let Some(norm) = normalize_hex_color(&raw) {
                self.accent = Some(norm);
            }
        }
        self.state_colors.sanitize();
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayConfig {
    pub style: String,
    pub theme: String,
    pub accent: Option<String>,
    pub reactive_preset: String,
    pub state_colors: StateColors,
    pub position: String,
    pub margin_x: i32,
    pub margin_y: i32,
    pub scale: f32,
    pub opacity: f32,
    pub idle_dim: f32,
    pub fps: u32,
    pub speed: f32,
    pub acting_speed_boost: f32,
    pub glow: f32,
    pub breathing: bool,
    pub show_ticks: bool,
    pub show_bar: bool,
    pub rgb_cycle: bool,
    pub action_flash: bool,
    pub backdrop: bool,
    pub click_rings: bool,
    pub physical_takeover: bool,
    pub policy_mode: String,
    pub confirm_high_impact: bool,
    pub never_ask_approval: bool,
    pub free_move: bool,
    pub pos_x: Option<i32>,
    pub pos_y: Option<i32>,
    pub physics: bool,
    pub bounciness: f32,
    pub friction: f32,
    pub gravity: f32,
    pub launch_at_startup: bool,
    pub capture_visible: bool,
    pub presets: BTreeMap<String, OverlayProfile>,
}

impl OverlayConfig {
    pub fn from_defaults() -> Self {
        let mut cfg = Self::default();
        cfg.apply_profile(&OverlayProfile::default());
        cfg
    }

    pub fn to_profile(&self) -> OverlayProfile {
        OverlayProfile {
            style: self.style.clone(),
            theme: self.theme.clone(),
            accent: self.accent.clone(),
            reactive_preset: self.reactive_preset.clone(),
            state_colors: self.state_colors.clone(),
            position: self.position.clone(),
            margin_x: self.margin_x,
            margin_y: self.margin_y,
            scale: self.scale,
            opacity: self.opacity,
            idle_dim: self.idle_dim,
            fps: self.fps,
            speed: self.speed,
            acting_speed_boost: self.acting_speed_boost,
            glow: self.glow,
            breathing: self.breathing,
            show_ticks: self.show_ticks,
            show_bar: self.show_bar,
            rgb_cycle: self.rgb_cycle,
            action_flash: self.action_flash,
            backdrop: self.backdrop,
            click_rings: self.click_rings,
            physical_takeover: self.physical_takeover,
            policy_mode: self.policy_mode.clone(),
            confirm_high_impact: self.confirm_high_impact,
            never_ask_approval: self.never_ask_approval,
            free_move: self.free_move,
            pos_x: self.pos_x,
            pos_y: self.pos_y,
            physics: self.physics,
            bounciness: self.bounciness,
            friction: self.friction,
            gravity: self.gravity,
        }
    }

    pub fn apply_profile(&mut self, p: &OverlayProfile) {
        self.style = p.style.clone();
        self.theme = p.theme.clone();
        self.accent = p.accent.clone();
        self.reactive_preset = p.reactive_preset.clone();
        self.state_colors = p.state_colors.clone();
        self.position = p.position.clone();
        self.margin_x = p.margin_x;
        self.margin_y = p.margin_y;
        self.scale = p.scale;
        self.opacity = p.opacity;
        self.idle_dim = p.idle_dim;
        self.fps = p.fps;
        self.speed = p.speed;
        self.acting_speed_boost = p.acting_speed_boost;
        self.glow = p.glow;
        self.breathing = p.breathing;
        self.show_ticks = p.show_ticks;
        self.show_bar = p.show_bar;
        self.rgb_cycle = p.rgb_cycle;
        self.action_flash = p.action_flash;
        self.backdrop = p.backdrop;
        self.click_rings = p.click_rings;
        self.physical_takeover = p.physical_takeover;
        self.policy_mode = p.policy_mode.clone();
        self.confirm_high_impact = p.confirm_high_impact;
        self.never_ask_approval = p.never_ask_approval;
        self.free_move = p.free_move;
        self.pos_x = p.pos_x;
        self.pos_y = p.pos_y;
        self.physics = p.physics;
        self.bounciness = p.bounciness;
        self.friction = p.friction;
        self.gravity = p.gravity;
    }

    pub fn sanitize(&mut self) {
        let mut p = self.to_profile();
        p.sanitize();
        self.apply_profile(&p);

        let mut clean = BTreeMap::new();
        for (name, mut prof) in std::mem::take(&mut self.presets) {
            if clean.len() >= MAX_PRESETS {
                break;
            }
            if let Some(norm_name) = sanitize_preset_name(&name) {
                prof.sanitize();
                clean.insert(norm_name, prof);
            }
        }
        self.presets = clean;
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OverlayPatch {
    pub style: Option<String>,
    pub theme: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub accent: Option<Option<String>>,
    pub reactive_preset: Option<String>,
    pub state_colors: Option<StateColorsPatch>,
    pub position: Option<String>,
    pub margin_x: Option<i32>,
    pub margin_y: Option<i32>,
    pub scale: Option<f32>,
    pub opacity: Option<f32>,
    pub idle_dim: Option<f32>,
    pub fps: Option<u32>,
    pub speed: Option<f32>,
    pub acting_speed_boost: Option<f32>,
    pub glow: Option<f32>,
    pub breathing: Option<bool>,
    pub show_ticks: Option<bool>,
    pub show_bar: Option<bool>,
    pub rgb_cycle: Option<bool>,
    pub action_flash: Option<bool>,
    pub backdrop: Option<bool>,
    pub click_rings: Option<bool>,
    pub physical_takeover: Option<bool>,
    pub policy_mode: Option<String>,
    pub confirm_high_impact: Option<bool>,
    pub never_ask_approval: Option<bool>,
    pub free_move: Option<bool>,
    pub pos_x: Option<i32>,
    pub pos_y: Option<i32>,
    pub physics: Option<bool>,
    pub bounciness: Option<f32>,
    pub friction: Option<f32>,
    pub gravity: Option<f32>,
    pub flick: Option<[f32; 2]>,
    pub launch_at_startup: Option<bool>,
    pub capture_visible: Option<bool>,
    pub save_preset: Option<String>,
    pub load_preset: Option<String>,
    pub delete_preset: Option<String>,
    pub reset: Option<bool>,
}

fn deserialize_double_option<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(de)?))
}

fn sanitize_preset_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
    {
        return None;
    }
    Some(trimmed.to_string())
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
pub(crate) struct Rgb(pub f32, pub f32, pub f32);

pub(crate) fn parse_hex_rgb(s: &str) -> Option<Rgb> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32;
    Some(Rgb(r, g, b))
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgb {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Rgb((r1 + m) * 255.0, (g1 + m) * 255.0, (b1 + m) * 255.0)
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("SkyEye").join("ui.json")
}

fn load_or_create_config() -> OverlayConfig {
    let path = config_path();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() <= MAX_UI_JSON_BYTES {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(mut cfg) = serde_json::from_str::<OverlayConfig>(&raw) {
                    cfg.sanitize();
                    // Never persist screen-capture exposure across restarts.
                    cfg.capture_visible = false;
                    return cfg;
                }
            }
        }
    }
    let cfg = OverlayConfig::from_defaults();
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

pub fn parse_mode_name(mode: &str) -> Option<u8> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "idle" | "watching" => Some(STATE_IDLE),
        "acting" => Some(STATE_ACTING),
        "paused" => Some(STATE_PAUSED),
        "speaking" => Some(STATE_SPEAKING),
        "stopped" => Some(STATE_STOPPED),
        _ => None,
    }
}

fn apply_state_color_slot(slot: &mut Option<String>, val: Option<Option<String>>, name: &str) -> Result<(), String> {
    if let Some(opt) = val {
        match opt {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    *slot = None;
                } else if let Some(norm) = normalize_hex_color(t) {
                    *slot = Some(norm);
                } else {
                    return Err(format!("invalid state_colors.{name} '{raw}' (expected #RRGGBB)"));
                }
            }
            None => *slot = None,
        }
    }
    Ok(())
}

pub type RightClickCb = Arc<dyn Fn(i32, i32) + Send + Sync>;

#[derive(Clone)]
pub struct OverlayHandle {
    state: Arc<AtomicU8>,
    running: Arc<AtomicBool>,
    recording_pulse: Arc<AtomicBool>,
    config: Arc<RwLock<OverlayConfig>>,
    cfg_gen: Arc<AtomicU64>,
    flash_epoch: Arc<AtomicU64>,
    preview_mode: Arc<AtomicU8>,
    preview_until_ms: Arc<AtomicU64>,
    origin_instant: Instant,
    force_click_through: Arc<AtomicBool>,
    dragging_flag: Arc<AtomicBool>,
    bounds: Arc<Mutex<(i32, i32, i32, i32)>>,
    flick_impulse: Arc<Mutex<Option<(f32, f32)>>>,
    right_click_cb: Arc<Mutex<Option<RightClickCb>>>,
    persist: bool,
}

impl OverlayHandle {
    pub fn disabled() -> Self {
        let cfg = load_or_create_config();
        Self {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            running: Arc::new(AtomicBool::new(false)),
            recording_pulse: Arc::new(AtomicBool::new(false)),
            config: Arc::new(RwLock::new(cfg)),
            cfg_gen: Arc::new(AtomicU64::new(1)),
            flash_epoch: Arc::new(AtomicU64::new(0)),
            preview_mode: Arc::new(AtomicU8::new(STATE_IDLE)),
            preview_until_ms: Arc::new(AtomicU64::new(0)),
            origin_instant: Instant::now(),
            force_click_through: Arc::new(AtomicBool::new(false)),
            dragging_flag: Arc::new(AtomicBool::new(false)),
            bounds: Arc::new(Mutex::new((1600, 860, BASE_W, BASE_H))),
            flick_impulse: Arc::new(Mutex::new(None)),
            right_click_cb: Arc::new(Mutex::new(None)),
            persist: true,
        }
    }

    pub fn spawn() -> Self {
        let cfg = load_or_create_config();
        let state = Arc::new(AtomicU8::new(STATE_IDLE));
        let running = Arc::new(AtomicBool::new(true));
        let recording_pulse = Arc::new(AtomicBool::new(false));
        let config = Arc::new(RwLock::new(cfg));
        let cfg_gen = Arc::new(AtomicU64::new(1));
        let flash_epoch = Arc::new(AtomicU64::new(0));
        let preview_mode = Arc::new(AtomicU8::new(STATE_IDLE));
        let preview_until_ms = Arc::new(AtomicU64::new(0));
        let origin_instant = Instant::now();
        let hwnd = Arc::new(AtomicIsize::new(0));
        let force_click_through = Arc::new(AtomicBool::new(false));
        let dragging_flag = Arc::new(AtomicBool::new(false));
        let bounds = Arc::new(Mutex::new((1600, 860, BASE_W, BASE_H)));
        let flick_impulse = Arc::new(Mutex::new(None));
        let right_click_cb = Arc::new(Mutex::new(None));

        let ctx = OverlayThreadCtx {
            mode: Arc::clone(&state),
            running: Arc::clone(&running),
            recording_pulse: Arc::clone(&recording_pulse),
            config: Arc::clone(&config),
            cfg_gen: Arc::clone(&cfg_gen),
            flash_epoch: Arc::clone(&flash_epoch),
            preview_mode: Arc::clone(&preview_mode),
            preview_until_ms: Arc::clone(&preview_until_ms),
            origin_instant,
            hwnd_slot: Arc::clone(&hwnd),
            force_click_through: Arc::clone(&force_click_through),
            dragging_flag: Arc::clone(&dragging_flag),
            bounds: Arc::clone(&bounds),
            flick_impulse: Arc::clone(&flick_impulse),
            right_click_cb: Arc::clone(&right_click_cb),
            persist: true,
        };
        let _ = thread::Builder::new()
            .name("skyeye-overlay".to_string())
            .spawn(move || overlay_thread(ctx));

        Self {
            state,
            running,
            recording_pulse,
            config,
            cfg_gen,
            flash_epoch,
            preview_mode,
            preview_until_ms,
            origin_instant,
            force_click_through,
            dragging_flag,
            bounds,
            flick_impulse,
            right_click_cb,
            persist: true,
        }
    }

    pub fn set_right_click_cb(&self, cb: RightClickCb) {
        if let Ok(mut g) = self.right_click_cb.lock() {
            *g = Some(cb);
        }
    }

    pub fn set_recording_pulse(&self, on: bool) {
        self.recording_pulse.store(on, Ordering::Relaxed);
    }

    pub fn dragging_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.dragging_flag)
    }

    pub fn orb_bounds(&self) -> (i32, i32, i32, i32) {
        self.bounds.lock().map(|b| *b).unwrap_or((1600, 860, BASE_W, BASE_H))
    }

    pub fn set_click_through(&self, on: bool) {
        // Apply purely via atomic flag; the owning overlay thread updates GWL_EXSTYLE
        // without blocking the Tokio HTTP thread on a cross-thread SetWindowLongW.
        self.force_click_through.store(on, Ordering::SeqCst);
    }

    pub fn set_mode(&self, mode: &str) {
        let v = parse_mode_name(mode).unwrap_or(STATE_IDLE);
        self.state.store(v, Ordering::Relaxed);
    }

    pub fn trigger_flash(&self) {
        self.flash_epoch.fetch_add(1, Ordering::Release);
    }

    pub fn preview_state(&self, mode: &str, duration_ms: u64) -> Result<(), String> {
        let Some(m) = parse_mode_name(mode) else {
            return Err(format!(
                "invalid preview state '{mode}' (expected idle, acting, speaking, paused, stopped)"
            ));
        };
        let dur = duration_ms.clamp(200, 10_000);
        let now_ms = self.origin_instant.elapsed().as_millis() as u64;
        self.preview_mode.store(m, Ordering::Release);
        self.preview_until_ms
            .store(now_ms.saturating_add(dur), Ordering::Release);
        if m == STATE_ACTING {
            self.trigger_flash();
        }
        Ok(())
    }

    pub fn get_config(&self) -> OverlayConfig {
        let mut cfg = self
            .config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|_| OverlayConfig::from_defaults());
        cfg.launch_at_startup = win32::is_launch_at_startup();
        cfg
    }

    pub fn is_capture_visible(&self) -> bool {
        self.config
            .read()
            .map(|c| c.capture_visible)
            .unwrap_or(false)
    }

    pub fn update_config(&self, patch: OverlayPatch) -> Result<OverlayConfig, String> {
        let mut next = self.get_config();

        if patch.reset == Some(true) {
            next.apply_profile(&OverlayProfile::default());
            next.capture_visible = false;
        }

        if let Some(name) = patch.load_preset {
            let key = name.trim();
            let Some(prof) = next.presets.get(key).cloned() else {
                return Err(format!("preset '{key}' not found"));
            };
            next.apply_profile(&prof);
        }

        if let Some(style) = patch.style {
            let s = style.trim().to_ascii_lowercase();
            if !STYLES.contains(&s.as_str()) {
                return Err(format!(
                    "invalid style '{style}' (expected one of: {})",
                    STYLES.join(", ")
                ));
            }
            next.style = s;
        }

        let mut theme_changed = false;
        if let Some(theme) = patch.theme {
            let t = theme.trim().to_ascii_lowercase();
            if !THEMES.contains(&t.as_str()) {
                return Err(format!(
                    "invalid theme '{theme}' (expected one of: {})",
                    THEMES.join(", ")
                ));
            }
            next.theme = t;
            theme_changed = true;
        }

        if let Some(rp) = patch.reactive_preset {
            let r = rp.trim().to_ascii_lowercase();
            if !REACTIVE_PRESETS.contains(&r.as_str()) {
                return Err(format!(
                    "invalid reactive_preset '{rp}' (expected one of: {})",
                    REACTIVE_PRESETS.join(", ")
                ));
            }
            next.reactive_preset = r;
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
                if theme_changed {
                    next.accent = None;
                }
            }
        }

        if let Some(sc) = patch.state_colors {
            apply_state_color_slot(&mut next.state_colors.idle, sc.idle, "idle")?;
            apply_state_color_slot(&mut next.state_colors.acting, sc.acting, "acting")?;
            apply_state_color_slot(&mut next.state_colors.speaking, sc.speaking, "speaking")?;
            apply_state_color_slot(&mut next.state_colors.paused, sc.paused, "paused")?;
            apply_state_color_slot(&mut next.state_colors.stopped, sc.stopped, "stopped")?;
        }

        let mut pos_preset_changed = false;
        if let Some(pos) = patch.position {
            let p = pos.trim().to_ascii_lowercase();
            if !POSITIONS.contains(&p.as_str()) {
                return Err(format!(
                    "invalid position '{pos}' (expected one of: {})",
                    POSITIONS.join(", ")
                ));
            }
            next.position = p;
            pos_preset_changed = true;
        }
        if patch.pos_x.is_some() || patch.pos_y.is_some() {
            if let Some(px) = patch.pos_x {
                next.pos_x = Some(px);
            }
            if let Some(py) = patch.pos_y {
                next.pos_y = Some(py);
            }
        } else if pos_preset_changed || patch.margin_x.is_some() || patch.margin_y.is_some() {
            next.pos_x = None;
            next.pos_y = None;
        }

        if let Some(mx) = patch.margin_x {
            next.margin_x = mx.clamp(0, 200);
        }
        if let Some(my) = patch.margin_y {
            next.margin_y = my.clamp(0, 200);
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
        if let Some(idle_dim) = patch.idle_dim {
            if !idle_dim.is_finite() {
                return Err("invalid idle_dim (must be finite number in 0.1..=1.0)".to_string());
            }
            next.idle_dim = idle_dim.clamp(0.1, 1.0);
        }
        if let Some(fps) = patch.fps {
            if !FPS_OPTIONS.contains(&fps) {
                return Err("invalid fps (expected 15, 30, or 60)".to_string());
            }
            next.fps = fps;
        }
        if let Some(speed) = patch.speed {
            if !speed.is_finite() {
                return Err("invalid speed (must be finite number in 0.2..=3.0)".to_string());
            }
            next.speed = speed.clamp(0.2, 3.0);
        }
        if let Some(boost) = patch.acting_speed_boost {
            if !boost.is_finite() {
                return Err("invalid acting_speed_boost (must be finite in 1.0..=5.0)".to_string());
            }
            next.acting_speed_boost = boost.clamp(1.0, 5.0);
        }
        if let Some(glow) = patch.glow {
            if !glow.is_finite() {
                return Err("invalid glow (must be finite number in 0.0..=2.0)".to_string());
            }
            next.glow = glow.clamp(0.0, 2.0);
        }
        if let Some(v) = patch.breathing {
            next.breathing = v;
        }
        if let Some(v) = patch.show_ticks {
            next.show_ticks = v;
        }
        if let Some(v) = patch.show_bar {
            next.show_bar = v;
        }
        if let Some(v) = patch.rgb_cycle {
            next.rgb_cycle = v;
        }
        if let Some(v) = patch.action_flash {
            next.action_flash = v;
        }
        if let Some(v) = patch.backdrop {
            next.backdrop = v;
        }
        if let Some(v) = patch.click_rings {
            next.click_rings = v;
        }
        if let Some(v) = patch.physical_takeover {
            next.physical_takeover = v;
        }
        if let Some(pm) = patch.policy_mode {
            let Some(norm) = normalize_policy_mode(&pm) else {
                return Err(format!(
                    "invalid policy_mode '{pm}' (expected auto, guide/dry_run, or confirm)"
                ));
            };
            next.policy_mode = norm.to_string();
        }
        if let Some(v) = patch.confirm_high_impact {
            next.confirm_high_impact = v;
        }
        if let Some(v) = patch.never_ask_approval {
            next.never_ask_approval = v;
        }
        if let Some(v) = patch.free_move {
            next.free_move = v;
        }
        if let Some(v) = patch.physics {
            next.physics = v;
        }
        if let Some(v) = patch.bounciness {
            if !v.is_finite() {
                return Err("invalid bounciness (0.3..=0.95)".to_string());
            }
            next.bounciness = v.clamp(0.3, 0.95);
        }
        if let Some(v) = patch.friction {
            if !v.is_finite() {
                return Err("invalid friction (0.92..=0.995)".to_string());
            }
            next.friction = v.clamp(0.92, 0.995);
        }
        if let Some(v) = patch.gravity {
            if !v.is_finite() {
                return Err("invalid gravity (0.0..=2.0)".to_string());
            }
            next.gravity = v.clamp(0.0, 2.0);
        }
        if let Some([vx, vy]) = patch.flick {
            if vx.is_finite() && vy.is_finite() {
                if let Ok(mut f) = self.flick_impulse.lock() {
                    *f = Some((vx.clamp(-2600.0, 2600.0), vy.clamp(-2600.0, 2600.0)));
                }
            }
        }
        if let Some(startup) = patch.launch_at_startup {
            if self.persist {
                win32::set_launch_at_startup(startup)?;
            }
            next.launch_at_startup = startup;
        } else {
            next.launch_at_startup = win32::is_launch_at_startup();
        }
        if let Some(cv) = patch.capture_visible {
            next.capture_visible = cv;
        }

        if let Some(del_name) = patch.delete_preset {
            next.presets.remove(del_name.trim());
        }
        if let Some(save_name) = patch.save_preset {
            let Some(clean_name) = sanitize_preset_name(&save_name) else {
                return Err("invalid preset name (1-32 chars: letters, digits, space, -, _)".to_string());
            };
            if !next.presets.contains_key(&clean_name) && next.presets.len() >= MAX_PRESETS {
                return Err(format!("maximum {MAX_PRESETS} saved presets reached"));
            }
            let prof = next.to_profile();
            next.presets.insert(clean_name, prof);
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

struct OverlayThreadCtx {
    mode: Arc<AtomicU8>,
    running: Arc<AtomicBool>,
    recording_pulse: Arc<AtomicBool>,
    config: Arc<RwLock<OverlayConfig>>,
    cfg_gen: Arc<AtomicU64>,
    flash_epoch: Arc<AtomicU64>,
    preview_mode: Arc<AtomicU8>,
    preview_until_ms: Arc<AtomicU64>,
    origin_instant: Instant,
    hwnd_slot: Arc<AtomicIsize>,
    force_click_through: Arc<AtomicBool>,
    dragging_flag: Arc<AtomicBool>,
    bounds: Arc<Mutex<(i32, i32, i32, i32)>>,
    flick_impulse: Arc<Mutex<Option<(f32, f32)>>>,
    right_click_cb: Arc<Mutex<Option<RightClickCb>>>,
    persist: bool,
}

struct OverlayWndState {
    dragging: bool,
    drag_offset: (i32, i32),
    vel_samples: VecDeque<(Instant, i32, i32)>,
    pos_f: (f32, f32),
    vel_f: (f32, f32),
    cur_w: i32,
    cur_h: i32,
    free_move: bool,
    physics: bool,
    pending_save_pos: Option<(i32, i32)>,
    dragging_flag: Arc<AtomicBool>,
    right_click_cb: Arc<Mutex<Option<RightClickCb>>>,
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayWndState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_LBUTTONDOWN => {
                if st.free_move {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        st.dragging = true;
                        st.dragging_flag.store(true, Ordering::SeqCst);
                        st.drag_offset = (
                            pt.x - st.pos_f.0.round() as i32,
                            pt.y - st.pos_f.1.round() as i32,
                        );
                        st.vel_f = (0.0, 0.0);
                        st.vel_samples.clear();
                        st.vel_samples.push_back((Instant::now(), pt.x, pt.y));
                        SetCapture(hwnd);
                    }
                    return LRESULT(0);
                }
            }
            WM_MOUSEMOVE => {
                if st.dragging {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        let (wl, wt, wr, wb) = win32::work_area_rect();
                        let nx = (pt.x - st.drag_offset.0).clamp(wl, (wr - st.cur_w).max(wl));
                        let ny = (pt.y - st.drag_offset.1).clamp(wt, (wb - st.cur_h).max(wt));
                        st.pos_f = (nx as f32, ny as f32);
                        let _ = SetWindowPos(
                            hwnd,
                            HWND::default(),
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        let now = Instant::now();
                        st.vel_samples.push_back((now, pt.x, pt.y));
                        while let Some((ts, _, _)) = st.vel_samples.front() {
                            if now.duration_since(*ts) > Duration::from_millis(85) && st.vel_samples.len() > 2 {
                                st.vel_samples.pop_front();
                            } else {
                                break;
                            }
                        }
                    }
                    return LRESULT(0);
                }
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED if st.dragging => {
                st.dragging = false;
                st.dragging_flag.store(false, Ordering::SeqCst);
                if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                }
                let mut launched = false;
                if st.physics && st.vel_samples.len() >= 2 {
                    if let (Some((t0, x0, y0)), Some((t1, x1, y1))) =
                        (st.vel_samples.front(), st.vel_samples.back())
                    {
                        let dt = t1.duration_since(*t0).as_secs_f32();
                        if dt >= 0.008 {
                            let vx = ((x1 - x0) as f32 / dt).clamp(-2600.0, 2600.0);
                            let vy = ((y1 - y0) as f32 / dt).clamp(-2600.0, 2600.0);
                            if vx.hypot(vy) >= 70.0 {
                                st.vel_f = (vx, vy);
                                launched = true;
                            }
                        }
                    }
                }
                if !launched {
                    st.vel_f = (0.0, 0.0);
                    st.pending_save_pos =
                        Some((st.pos_f.0.round() as i32, st.pos_f.1.round() as i32));
                }
                st.vel_samples.clear();
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                if let Some(cb) = st.right_click_cb.lock().ok().and_then(|g| g.clone()) {
                    let cx = st.pos_f.0.round() as i32 + st.cur_w / 2;
                    let cy = st.pos_f.1.round() as i32 + st.cur_h / 2;
                    cb(cx, cy);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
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

fn derive_palette_from_color(hex_c: Rgb, mode: u8, speed: f32) -> Palette {
    let dim = scale_rgb(hex_c, 0.28);
    let mid = match mode {
        STATE_SPEAKING => lerp_rgb(hex_c, Rgb(255.0, 255.0, 255.0), 0.24),
        STATE_PAUSED | STATE_STOPPED => scale_rgb(hex_c, 0.72),
        _ => hex_c,
    };
    let core = lerp_rgb(hex_c, Rgb(255.0, 255.0, 255.0), 0.82);
    Palette {
        dim,
        mid,
        core,
        speed,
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
    glow: f32,
    breathing: bool,
    show_ticks: bool,
    show_bar: bool,
    backdrop: bool,
}

impl<'a> Canvas<'a> {
    #[inline]
    fn blend(&mut self, x: i32, y: i32, rgb: Rgb, a: f32) {
        blend_px(self.buf, self.w, self.h, x, y, rgb, a);
    }

    #[inline]
    fn pulse(&self, t: f32, freq: f32, amp: f32) -> f32 {
        if self.breathing {
            (1.0 - amp) + amp * (t * freq).sin()
        } else {
            1.0
        }
    }
}

fn effective_speed(cfg: &OverlayConfig, mode: u8) -> f32 {
    let base = match mode {
        STATE_ACTING => 0.85 * cfg.acting_speed_boost,
        STATE_SPEAKING => 1.95,
        STATE_PAUSED => 0.55,
        STATE_STOPPED => 0.35,
        _ => 0.85,
    };
    (base * cfg.speed).clamp(0.15, 12.0)
}

fn reactive_preset_palette(preset: &str, mode: u8, speed: f32) -> Option<Palette> {
    let c = match preset {
        "combat" => match mode {
            STATE_ACTING => Rgb(255.0, 36.0, 66.0),     // #FF2442 crimson red
            STATE_SPEAKING => Rgb(251.0, 191.0, 36.0),  // gold
            STATE_PAUSED => Rgb(245.0, 158.0, 11.0),    // amber
            STATE_STOPPED => Rgb(185.0, 28.0, 28.0),    // dark red
            _ => Rgb(0.0, 168.0, 255.0),                // #00A8FF calm electric blue
        },
        "stealth" => match mode {
            STATE_ACTING => Rgb(0.0, 240.0, 255.0),     // #00F0FF bright cyan
            STATE_SPEAKING => Rgb(186.0, 230.0, 253.0), // crisp ice
            STATE_PAUSED => Rgb(148.0, 163.0, 184.0),   // slate
            STATE_STOPPED => Rgb(239.0, 68.0, 68.0),
            _ => Rgb(136.0, 153.0, 170.0),              // #8899AA dim silver
        },
        "overdrive" => match mode {
            STATE_ACTING => Rgb(255.0, 0.0, 170.0),     // #FF00AA plasma magenta
            STATE_SPEAKING => Rgb(255.0, 230.0, 0.0),   // #FFE600 electric gold
            STATE_PAUSED => Rgb(245.0, 158.0, 11.0),
            STATE_STOPPED => Rgb(239.0, 68.0, 68.0),
            _ => Rgb(0.0, 255.0, 136.0),                // #00FF88 emerald
        },
        _ => return None,
    };
    Some(derive_palette_from_color(c, mode, speed))
}

fn resolve_palette(cfg: &OverlayConfig, mode: u8, t: f32) -> Palette {
    let speed = effective_speed(cfg, mode);

    if cfg.rgb_cycle || cfg.reactive_preset == "rainbow" {
        let hue = (t * 0.22 * speed.max(0.4) + (mode as f32) * 0.14).rem_euclid(1.0);
        let mid = hsv_to_rgb(hue, 0.88, 0.96);
        let dim = hsv_to_rgb(hue, 0.85, 0.28);
        let core = lerp_rgb(mid, Rgb(255.0, 255.0, 255.0), 0.82);
        return Palette {
            dim,
            mid,
            core,
            speed,
        };
    }

    if let Some(hex_str) = cfg.state_colors.for_mode(mode) {
        if let Some(rgb) = parse_hex_rgb(hex_str) {
            return derive_palette_from_color(rgb, mode, speed);
        }
    }

    if cfg.reactive_preset != "theme" {
        if let Some(p) = reactive_preset_palette(&cfg.reactive_preset, mode, speed) {
            return p;
        }
    }

    let accent = cfg.accent.as_deref().and_then(parse_hex_rgb);
    theme_palette(&cfg.theme, accent, mode, speed)
}

fn theme_palette(theme: &str, accent: Option<Rgb>, mode: u8, speed: f32) -> Palette {
    if mode == STATE_PAUSED && theme != "amber" {
        return Palette {
            dim: Rgb(74.0, 50.0, 10.0),
            mid: Rgb(245.0, 158.0, 11.0),
            core: Rgb(254.0, 243.0, 199.0),
            speed,
        };
    }
    if mode == STATE_STOPPED && theme != "crimson" {
        return Palette {
            dim: Rgb(79.0, 22.0, 30.0),
            mid: Rgb(239.0, 68.0, 68.0),
            core: Rgb(254.0, 226.0, 226.0),
            speed,
        };
    }

    if let Some(hex_c) = accent {
        return derive_palette_from_color(hex_c, mode, speed);
    }

    let (dim, mid, core) = match theme {
        "crimson" => match mode {
            STATE_ACTING => (
                Rgb(94.0, 20.0, 16.0),
                Rgb(244.0, 63.0, 94.0),
                Rgb(254.0, 240.0, 138.0),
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
                Rgb(253.0, 224.0, 71.0),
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
    Palette {
        dim,
        mid,
        core,
        speed,
    }
}

/// Premultiplied alpha-over blend onto BGRA buffer
#[inline]
pub(crate) fn blend_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: Rgb, a: f32) {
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

pub(crate) struct TextDraw<'a> {
    pub rect: [i32; 4],
    pub text: &'a str,
    pub font_px: i32,
    pub bold: bool,
    pub rgb: Rgb,
    pub alpha: f32,
}

/// Draw anti-aliased text onto a premultiplied BGRA buffer via offscreen GDI coverage rasterization.
pub(crate) fn draw_text_premul(
    buf: &mut [u8],
    buf_w: i32,
    buf_h: i32,
    spec: TextDraw<'_>,
) {
    let [x, y, max_w, max_h] = spec.rect;
    if spec.text.is_empty() || max_w <= 2 || max_h <= 2 || spec.alpha <= 0.01 {
        return;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: max_w,
                biHeight: -max_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut ptr, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        if ptr.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(dc);
            return;
        }
        let old_bmp = SelectObject(dc, hbmp);
        let scratch = std::slice::from_raw_parts_mut(ptr as *mut u8, (max_w * max_h * 4) as usize);
        scratch.fill(0);

        let weight = if spec.bold { 650 } else { 450 };
        let hfont = CreateFontW(
            -spec.font_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            0,
            0,
            0,
            ANTIALIASED_QUALITY.0 as u32,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, hfont);
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));

        let mut wide: Vec<u16> = spec.text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: max_w,
            bottom: max_h,
        };
        let _ = DrawTextW(
            dc,
            &mut wide,
            &mut rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        for sy in 0..max_h {
            for sx in 0..max_w {
                let si = ((sy * max_w + sx) * 4) as usize;
                let cov = scratch[si].max(scratch[si + 1]).max(scratch[si + 2]) as f32 / 255.0;
                if cov > 0.02 {
                    blend_px(buf, buf_w, buf_h, x + sx, y + sy, spec.rgb, spec.alpha * cov);
                }
            }
        }

        SelectObject(dc, old_font);
        let _ = DeleteObject(hfont);
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(dc);
    }
}

fn draw_backdrop_disc(c: &mut Canvas<'_>, cx: f32, cy: f32, radius: f32, pal: Palette) {
    if !c.backdrop {
        return;
    }
    let glass = Rgb(6.0, 11.0, 18.0);
    let rim = lerp_rgb(pal.dim, pal.mid, 0.50);
    let max_y = (((cy + radius + 3.0) * c.scale).ceil() as i32).min(c.h);
    let min_y = (((cy - radius - 3.0) * c.scale).floor() as i32).max(0);
    for y in min_y..max_y {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > radius + 1.5 {
                continue;
            }
            if r < radius {
                let fade = ((radius - r) / 5.0).clamp(0.0, 1.0);
                c.blend(x, y, glass, fade * 0.64);
            }
            let d_rim = (r - (radius - 0.8)).abs();
            if d_rim < 1.4 {
                let aa = (1.0 - d_rim / 1.4).clamp(0.0, 1.0);
                c.blend(x, y, rim, aa * 0.44);
            }
        }
    }
}

fn draw_activity_bar(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    if !c.show_bar {
        return;
    }
    let n_bar = 11i32;
    let bar_w = n_bar * 8 - 3;
    let start_bx = (BASE_W - bar_w) as f32 * 0.5;
    let by = 140.0f32;
    let y0 = (by * c.scale).floor() as i32;
    let y1 = ((by + 5.5) * c.scale).ceil() as i32;

    if c.backdrop {
        let bg_x0 = ((start_bx - 4.0) * c.scale).floor() as i32;
        let bg_x1 = ((start_bx + bar_w as f32 + 4.0) * c.scale).ceil() as i32;
        let bg_y0 = ((by - 2.0) * c.scale).floor() as i32;
        let bg_y1 = ((by + 7.5) * c.scale).ceil() as i32;
        let glass = Rgb(6.0, 11.0, 18.0);
        for yy in bg_y0..bg_y1 {
            for xx in bg_x0..bg_x1 {
                c.blend(xx, yy, glass, 0.58);
            }
        }
    }

    for i in 0..n_bar {
        let bx = start_bx + i as f32 * 8.0;
        let center_d = ((i as f32) - (n_bar - 1) as f32 * 0.5).abs() / 5.0;
        let level = match mode {
            STATE_ACTING | STATE_SPEAKING => {
                let amp = (0.45 + 0.55 * (t * pal.speed * 6.0 + i as f32 * 0.85).sin().abs())
                    * (1.0 - center_d * 0.55);
                amp.clamp(0.18, 1.0)
            }
            STATE_PAUSED | STATE_STOPPED => 0.42 * (1.0 - center_d * 0.4),
            _ => (0.34 + 0.24 * (t * 2.1 - center_d * 2.5).sin().abs()).clamp(0.22, 0.70),
        };
        let bar_c = lerp_rgb(pal.dim, if level > 0.72 { pal.core } else { pal.mid }, level);
        let alpha = 0.45 + 0.55 * level;
        let x0 = (bx * c.scale).floor() as i32;
        let x1 = ((bx + 5.0) * c.scale).ceil() as i32;
        for yy in y0..y1 {
            for xx in x0..x1 {
                c.blend(xx, yy, bar_c, alpha);
            }
        }
    }
}

fn draw_shockwave(c: &mut Canvas<'_>, cy_logical: f32, flash_age: f32, pal: Palette) {
    if !(0.0..FLASH_DURATION_S).contains(&flash_age) {
        return;
    }
    let p = (flash_age / FLASH_DURATION_S).clamp(0.0, 1.0);
    let ring_r = 12.0 + p * 52.0;
    let fade = (1.0 - p).powi(2) * 0.95;
    let cx = (BASE_W as f32) * 0.5;

    for y in 0..c.h {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy_logical;
            let r = (dx * dx + dy * dy).sqrt();
            let d = (r - ring_r).abs();
            if d < 3.2 {
                let aa = (1.0 - d / 3.2).clamp(0.0, 1.0);
                c.blend(x, y, pal.core, aa * fade);
            }
        }
    }
}

/// Style 1: `jarvis`
fn render_jarvis_hud(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let pulse = c.pulse(t, pal.speed * 2.2, 0.12);

    let outer_rot = t * pal.speed * 0.72;
    let inner_rot = -t * pal.speed * 1.15;
    let tick_rot = t * pal.speed * 0.35;
    let glass_bg = scale_rgb(pal.dim, 0.32);

    draw_backdrop_disc(c, cx, cy, 65.5, pal);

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
                c.blend(x, y, glass_bg, edge_fade * 0.32);
            }

            if r < 46.0 && c.glow > 0.01 {
                let k = 1.0 - r / 46.0;
                c.blend(x, y, pal.mid, k * k * 0.28 * pulse * c.glow);
            }

            let d_outer = (r - 60.0).abs();
            if d_outer < 2.6 {
                let aa = (1.0 - d_outer / 2.6).clamp(0.0, 1.0);
                let rel = (theta - outer_rot).rem_euclid(TAU);
                let seg = rel % (TAU / 3.0);
                if seg < 1.38 {
                    let seg_edge = (seg.min(1.38 - seg) / 0.14).clamp(0.0, 1.0);
                    c.blend(x, y, pal.mid, aa * seg_edge * 0.98 * pulse);
                }
            }

            let d_mid = (r - 53.5).abs();
            if d_mid < 1.55 {
                let aa = (1.0 - d_mid / 1.55).clamp(0.0, 1.0);
                let rel = (theta - inner_rot).rem_euclid(TAU);
                let dash = rel % (TAU / 12.0);
                if dash < 0.28 {
                    let glow_c = lerp_rgb(pal.mid, pal.core, 0.40);
                    c.blend(x, y, glow_c, aa * 0.86);
                }
            }

            if c.show_ticks && (46.8..=50.2).contains(&r) {
                let rel = (theta - tick_rot).rem_euclid(TAU);
                let step = TAU / 24.0;
                let nearest = ((rel / step).round() * step) % TAU;
                let d_ang = angle_diff(rel, nearest).abs() * r;
                if d_ang < 1.1 {
                    let aa = (1.0 - d_ang / 1.1).clamp(0.0, 1.0);
                    let major = ((rel / step).round() as i32) % 6 == 0;
                    c.blend(
                        x,
                        y,
                        if major { pal.core } else { pal.mid },
                        aa * if major { 0.94 } else { 0.56 },
                    );
                }
            }

            let d_in = (r - 43.0).abs();
            if d_in < 1.35 {
                let aa = (1.0 - d_in / 1.35).clamp(0.0, 1.0);
                c.blend(x, y, pal.mid, aa * 0.72 * pulse);
            }
        }
    }

    let grid_n = 17i32;
    let center_i = (grid_n - 1) as f32 * 0.5;
    let cell = 4.6f32;
    let orb_origin_x = cx - center_i * cell;
    let orb_origin_y = cy - center_i * cell;
    let dot_r = 1.85 * c.scale;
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
            let energy = ((1.0 - norm * 0.72) * (0.50 + 0.50 * wave) * pulse).clamp(0.0, 1.0);

            let dot_c = if energy > 0.65 {
                lerp_rgb(pal.mid, pal.core, (energy - 0.65) / 0.35)
            } else {
                lerp_rgb(pal.dim, pal.mid, energy / 0.65)
            };
            let dot_a = (0.45 + 0.55 * energy).clamp(0.0, 1.0);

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

/// Style 2: `arc`
fn render_arc_reactor(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let pulse = c.pulse(t, pal.speed * 2.6, 0.14);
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

            if c.show_ticks && (31.5..=35.5).contains(&r) {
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
                let a = (k * k * 0.95 * c.glow.max(0.4) + k * 0.25) * pulse;
                c.blend(x, y, core_glow, a);
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

/// Style 3: `ring`
fn render_neon_ring(c: &mut Canvas<'_>, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 76.0f32;
    let breath = if c.breathing {
        1.0 + 0.035 * (t * pal.speed * 2.4).sin()
    } else {
        1.0
    };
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
            if r > 64.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            let d_main = (r - r_main).abs();
            if d_main < 11.0 && c.glow > 0.01 {
                let halo = (1.0 - d_main / 11.0).powi(3);
                c.blend(x, y, pal.dim, halo * 0.45 * c.glow);
            }

            if d_main < 2.35 {
                let aa = (1.0 - d_main / 2.35).clamp(0.0, 1.0);
                let behind = (comet_ang - theta).rem_euclid(TAU);
                let tail = if behind < 2.2 {
                    ((2.2 - behind) / 2.2).powf(1.8)
                } else {
                    0.0
                };
                let col = lerp_rgb(pal.mid, pal.core, tail * 0.9);
                c.blend(x, y, col, aa * (0.76 + 0.24 * tail));
            }

            let d_echo = (r - r_echo).abs();
            if d_echo < 1.35 {
                let aa = (1.0 - d_echo / 1.35).clamp(0.0, 1.0);
                let echo_pulse = if c.breathing {
                    0.40 + 0.24 * (t * pal.speed * 2.4 + 1.1).sin()
                } else {
                    0.50
                };
                c.blend(x, y, pal.mid, aa * echo_pulse);
            }
        }
    }
}

/// Style 4: `orb`
fn render_plasma_orb(c: &mut Canvas<'_>, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let bob = if c.breathing {
        (t * pal.speed * 2.0).sin() * 2.6
    } else {
        0.0
    };
    let cy = 76.0f32 + bob;
    let orb_r = 32.0
        + if c.breathing {
            1.4 * (t * pal.speed * 2.9).sin()
        } else {
            0.0
        };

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
                if c.glow > 0.01 {
                    let k = (1.0 - (r - orb_r) / 18.0).clamp(0.0, 1.0);
                    c.blend(x, y, pal.mid, k * k * 0.36 * c.glow);
                }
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

/// Style 5: `radar` — Sweeping sonar beam + range rings + activity blips
fn render_radar_hud(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let sweep_ang = t * pal.speed * 1.85;
    let glass_bg = scale_rgb(pal.dim, 0.38);

    const BLIPS: [(f32, f32, f32); 4] = [
        (24.0, 0.9, 1.0),
        (42.0, 2.6, 1.3),
        (33.0, 4.4, 0.8),
        (49.0, 5.5, 1.1),
    ];

    let max_y = ((136.0 * c.scale).ceil() as i32).min(c.h);
    for y in 0..max_y {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 64.0 {
                continue;
            }
            let theta = dy.atan2(dx);

            if r < 61.0 {
                let edge = ((61.0 - r) / 8.0).clamp(0.0, 1.0);
                c.blend(x, y, glass_bg, edge * 0.46);
            }

            // Sweeping phosphor wedge
            if r < 57.0 {
                let behind = (sweep_ang - theta).rem_euclid(TAU);
                if behind < 1.35 {
                    let wake = (1.0 - behind / 1.35).powf(2.2);
                    let beam_edge = if behind < 0.05 { 1.0 } else { 0.45 * c.glow.max(0.3) };
                    c.blend(
                        x,
                        y,
                        if behind < 0.06 { pal.core } else { pal.mid },
                        wake * beam_edge * 0.65,
                    );
                }
            }

            // Concentric range rings
            for rr in [20.0f32, 39.0, 57.5] {
                let d_r = (r - rr).abs();
                if d_r < 1.15 {
                    let aa = (1.0 - d_r / 1.15).clamp(0.0, 1.0);
                    c.blend(x, y, pal.mid, aa * if rr > 50.0 { 0.78 } else { 0.36 });
                }
            }

            // Crosshair lines
            if r < 56.0 && (dx.abs() < 0.7 || dy.abs() < 0.7) {
                c.blend(x, y, pal.dim, 0.55);
            }

            // Compass ticks
            if c.show_ticks && (58.0..=61.5).contains(&r) {
                let step = TAU / 24.0;
                let nearest = ((theta.rem_euclid(TAU) / step).round() * step) % TAU;
                let d_ang = angle_diff(theta, nearest).abs() * r;
                if d_ang < 0.85 {
                    let aa = (1.0 - d_ang / 0.85).clamp(0.0, 1.0);
                    c.blend(x, y, pal.core, aa * 0.65);
                }
            }
        }
    }

    // Target blips that flare when swept
    let active_blips = match mode {
        STATE_ACTING | STATE_SPEAKING => 4,
        _ => 2,
    };
    for &(br, ba, drift) in &BLIPS[..active_blips] {
        let ang = ba + (t * 0.25 * drift).sin() * 0.15;
        let bx = cx + br * ang.cos();
        let by = cy + br * ang.sin();
        let behind = (sweep_ang - ang).rem_euclid(TAU);
        let flare = (1.0 - (behind / TAU)).powf(2.4);
        let blip_r = (2.6 + 1.8 * flare) * c.scale;
        let span = blip_r.ceil() as i32;
        let px_c = bx * c.scale;
        let py_c = by * c.scale;
        let ix = px_c.round() as i32;
        let iy = py_c.round() as i32;
        let col = lerp_rgb(pal.mid, pal.core, flare);
        for dy in -span..=span {
            for dx in -span..=span {
                let fx = (ix + dx) as f32 + 0.5 - px_c;
                let fy = (iy + dy) as f32 + 0.5 - py_c;
                let d = (fx * fx + fy * fy).sqrt();
                if d < blip_r {
                    let aa = (1.0 - d / blip_r).clamp(0.0, 1.0);
                    c.blend(ix + dx, iy + dy, col, aa * (0.25 + 0.75 * flare));
                }
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

/// Style 6: `matrix` — Circular digital-rain LED core
fn render_matrix_hud(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 68.0f32;
    let glass_bg = scale_rgb(pal.dim, 0.36);

    let max_y = ((136.0 * c.scale).ceil() as i32).min(c.h);
    for y in 0..max_y {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let dx = lx - cx;
            let dy = ly - cy;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 64.0 {
                continue;
            }
            if r < 60.0 {
                let edge = ((60.0 - r) / 10.0).clamp(0.0, 1.0);
                c.blend(x, y, glass_bg, edge * 0.45);
            }
            let d_rim = (r - 58.0).abs();
            if d_rim < 1.5 {
                let aa = (1.0 - d_rim / 1.5).clamp(0.0, 1.0);
                c.blend(x, y, pal.mid, aa * 0.72);
            }
            if c.show_ticks && (52.5..=55.0).contains(&r) {
                let theta = dy.atan2(dx);
                let step = TAU / 20.0;
                let nearest = ((theta.rem_euclid(TAU) / step).round() * step) % TAU;
                if angle_diff(theta, nearest).abs() * r < 0.8 {
                    c.blend(x, y, pal.core, 0.45);
                }
            }
        }
    }

    // 13×13 digital-rain LED matrix
    let grid = 13i32;
    let half = (grid - 1) as f32 * 0.5;
    let step = 6.2f32;
    let origin_x = cx - half * step;
    let origin_y = cy - half * step;
    let cell_r = 2.0 * c.scale;
    let span = cell_r.ceil() as i32;

    for gx in 0..grid {
        let col_hash = ((gx * 73 + 19) % 17) as f32;
        let col_speed = pal.speed * (3.6 + (col_hash / 17.0) * 3.8);
        let phase = (col_hash * 0.71) % 13.0;
        let head = (t * col_speed + phase).rem_euclid(grid as f32 + 4.0);

        for gy in 0..grid {
            let dgx = gx as f32 - half;
            let dgy = gy as f32 - half;
            if (dgx * dgx + dgy * dgy).sqrt() > 6.35 {
                continue;
            }
            let trail = (head - gy as f32).rem_euclid(grid as f32 + 4.0);
            let intensity = if trail < 0.9 {
                1.0
            } else if trail < 5.5 {
                (1.0 - trail / 5.5).powf(1.4) * 0.82
            } else {
                0.10
            };
            let flicker = 0.82 + 0.18 * ((t * 9.0 + gx as f32 * 3.1 + gy as f32 * 1.7).sin());
            let e = (intensity * flicker).clamp(0.08, 1.0);
            let col = if e > 0.78 {
                lerp_rgb(pal.mid, pal.core, (e - 0.78) / 0.22)
            } else {
                lerp_rgb(pal.dim, pal.mid, e / 0.78)
            };

            let px_c = (origin_x + gx as f32 * step) * c.scale;
            let py_c = (origin_y + gy as f32 * step) * c.scale;
            let ix = px_c.round() as i32;
            let iy = py_c.round() as i32;
            for dy in -span..=span {
                for dx in -span..=span {
                    if (ix + dx - px_c.round() as i32).abs() <= span
                        && (iy + dy - py_c.round() as i32).abs() <= span
                    {
                        let fx = (ix + dx) as f32 + 0.5 - px_c;
                        let fy = (iy + dy) as f32 + 0.5 - py_c;
                        if fx.abs() < cell_r && fy.abs() < cell_r {
                            c.blend(ix + dx, iy + dy, col, 0.22 + 0.76 * e);
                        }
                    }
                }
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

/// Style 7: `waveform` — Horizontal sci-fi oscilloscope + EQ spectrum bars
fn render_waveform_hud(c: &mut Canvas<'_>, mode: u8, t: f32, pal: Palette) {
    let cx = (BASE_W as f32) * 0.5;
    let cy = 72.0f32;
    let glass_bg = scale_rgb(pal.dim, 0.36);

    // Rounded HUD pill backdrop (128x74 around cy=72)
    let half_w = 58.0f32;
    let half_h = 30.0f32;
    let corner_r = 14.0f32;

    for y in 0..c.h {
        let ly = (y as f32 + 0.5) / c.scale;
        for x in 0..c.w {
            let lx = (x as f32 + 0.5) / c.scale;
            let qx = (lx - cx).abs() - (half_w - corner_r);
            let qy = (ly - cy).abs() - (half_h - corner_r);
            let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - corner_r;
            if sdf < 2.0 {
                if sdf < 0.0 {
                    c.blend(x, y, if c.backdrop { Rgb(6.0, 11.0, 18.0) } else { glass_bg }, if c.backdrop { 0.72 } else { 0.56 });
                }
                let rim = (1.0 - sdf.abs() / 1.8).clamp(0.0, 1.0);
                if rim > 0.0 {
                    c.blend(x, y, pal.mid, rim * 0.88);
                }
            }
        }
    }

    // 19 equalizer bars inside the pill
    let n_bars = 19i32;
    let bar_spacing = 5.4f32;
    let start_x = cx - ((n_bars - 1) as f32 * bar_spacing) * 0.5;
    let amp_mul = match mode {
        STATE_ACTING | STATE_SPEAKING => 22.0,
        STATE_PAUSED | STATE_STOPPED => 5.0,
        _ => 10.5,
    };

    for i in 0..n_bars {
        let bx = start_x + i as f32 * bar_spacing;
        let norm_x = ((i as f32) / (n_bars - 1) as f32 - 0.5).abs() * 2.0;
        let env = 1.0 - norm_x * 0.55;
        let w = (0.35 + 0.65 * (t * pal.speed * 5.2 + i as f32 * 0.65).sin().abs()) * env;
        let h_half = (2.5 + w * amp_mul).min(24.0);
        let col = lerp_rgb(pal.dim, if w > 0.68 { pal.core } else { pal.mid }, w);

        let x0 = ((bx - 1.5) * c.scale).floor() as i32;
        let x1 = ((bx + 1.5) * c.scale).ceil() as i32;
        let y0 = ((cy - h_half) * c.scale).floor() as i32;
        let y1 = ((cy + h_half) * c.scale).ceil() as i32;
        for yy in y0..y1 {
            for xx in x0..x1 {
                c.blend(xx, yy, col, 0.35 + 0.60 * w);
            }
        }
    }

    // Overlaid glowing oscilloscope trace
    let x_min = ((cx - 52.0) * c.scale).floor() as i32;
    let x_max = ((cx + 52.0) * c.scale).ceil() as i32;
    let trace_amp = match mode {
        STATE_ACTING | STATE_SPEAKING => 17.0,
        STATE_PAUSED | STATE_STOPPED => 2.5,
        _ => 7.5,
    };
    for x in x_min..=x_max {
        let lx = (x as f32 + 0.5) / c.scale;
        let u = (lx - cx) / 52.0;
        let env = (1.0 - u * u).max(0.0);
        let wave = (u * 7.0 - t * pal.speed * 6.5).sin() * 0.65
            + (u * 13.0 + t * pal.speed * 9.0).cos() * 0.35;
        let target_y = cy + wave * trace_amp * env;
        let iy = (target_y * c.scale).round() as i32;
        for dy in -2..=2 {
            let fy = (iy + dy) as f32 + 0.5 - target_y * c.scale;
            let d = fy.abs() / c.scale;
            if d < 1.7 {
                let aa = (1.0 - d / 1.7).clamp(0.0, 1.0);
                c.blend(x, iy + dy, pal.core, aa * 0.95);
            }
        }
    }

    draw_activity_bar(c, mode, t, pal);
}

pub fn render_overlay_frame(
    buf: &mut [u8],
    w: i32,
    h: i32,
    cfg: &OverlayConfig,
    mode: u8,
    t: f32,
    flash_age: Option<f32>,
) {
    buf.fill(0);
    if cfg.style == "off" {
        return;
    }
    let pal = resolve_palette(cfg, mode, t);
    let scale = cfg.scale.clamp(0.6, 1.5);
    let mut c = Canvas {
        buf,
        w,
        h,
        scale,
        glow: cfg.glow.clamp(0.0, 2.0),
        breathing: cfg.breathing,
        show_ticks: cfg.show_ticks,
        show_bar: cfg.show_bar,
        backdrop: cfg.backdrop,
    };

    if cfg.backdrop && matches!(cfg.style.as_str(), "arc" | "ring" | "orb" | "radar" | "matrix") {
        let (bcx, bcy, br) = match cfg.style.as_str() {
            "ring" => (BASE_W as f32 * 0.5, 76.0, 62.0),
            "orb" => (BASE_W as f32 * 0.5, 76.0, 50.0),
            _ => (BASE_W as f32 * 0.5, 68.0, 65.5),
        };
        draw_backdrop_disc(&mut c, bcx, bcy, br, pal);
    }

    match cfg.style.as_str() {
        "arc" => render_arc_reactor(&mut c, mode, t, pal),
        "ring" => render_neon_ring(&mut c, t, pal),
        "orb" => render_plasma_orb(&mut c, t, pal),
        "radar" => render_radar_hud(&mut c, mode, t, pal),
        "matrix" => render_matrix_hud(&mut c, mode, t, pal),
        "waveform" => render_waveform_hud(&mut c, mode, t, pal),
        _ => render_jarvis_hud(&mut c, mode, t, pal),
    }

    if cfg.action_flash {
        if let Some(age) = flash_age {
            let cy_shock = match cfg.style.as_str() {
                "ring" | "orb" => 76.0,
                "waveform" => 72.0,
                _ => 68.0,
            };
            draw_shockwave(&mut c, cy_shock, age, pal);
        }
    }
}

fn compute_position(cfg: &OverlayConfig, wl: i32, wt: i32, wr: i32, wb: i32, w: i32, h: i32) -> (i32, i32) {
    if cfg.free_move {
        if let (Some(px), Some(py)) = (cfg.pos_x, cfg.pos_y) {
            return (
                px.clamp(wl, (wr - w).max(wl)),
                py.clamp(wt, (wb - h).max(wt)),
            );
        }
    }
    let mx = cfg.margin_x.clamp(0, 200);
    let my = cfg.margin_y.clamp(0, 200);
    let sw = (wr - wl).max(1);
    let center_x = wl + ((sw - w) / 2).max(0);
    match cfg.position.as_str() {
        "top-left" => (wl + mx, wt + my),
        "top-center" => (center_x, wt + my),
        "top-right" => ((wr - w - mx).max(wl), wt + my),
        "bottom-left" => (wl + mx, (wb - h - my).max(wt)),
        "bottom-center" => (center_x, (wb - h - my).max(wt)),
        _ => ((wr - w - mx).max(wl), (wb - h - my).max(wt)),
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
            biHeight: -h,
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

fn overlay_thread(ctx: OverlayThreadCtx) {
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

        let mut cur_cfg = ctx
            .config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|_| OverlayConfig::from_defaults());
        let mut last_gen = ctx.cfg_gen.load(Ordering::Acquire);
        let mut last_flash = ctx.flash_epoch.load(Ordering::Acquire);
        let mut cur_w = (BASE_W as f32 * cur_cfg.scale).round().max(32.0) as i32;
        let mut cur_h = (BASE_H as f32 * cur_cfg.scale).round().max(32.0) as i32;

        let (wl, wt, wr, wb) = win32::work_area_rect();
        let (init_x, init_y) = compute_position(&cur_cfg, wl, wt, wr, wb, cur_w, cur_h);

        let want_initial_ct =
            ctx.force_click_through.load(Ordering::SeqCst) || cur_cfg.style == "off" || !cur_cfg.free_move;
        let mut ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if want_initial_ct {
            ex_style |= WS_EX_TRANSPARENT;
        }

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeHUD"),
            WS_POPUP,
            init_x,
            init_y,
            cur_w,
            cur_h,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let wnd_state = Box::new(OverlayWndState {
            dragging: false,
            drag_offset: (0, 0),
            vel_samples: VecDeque::with_capacity(16),
            pos_f: (init_x as f32, init_y as f32),
            vel_f: (0.0, 0.0),
            cur_w,
            cur_h,
            free_move: cur_cfg.free_move,
            physics: cur_cfg.physics,
            pending_save_pos: None,
            dragging_flag: Arc::clone(&ctx.dragging_flag),
            right_click_cb: Arc::clone(&ctx.right_click_cb),
        });
        let wnd_ptr = Box::into_raw(wnd_state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, wnd_ptr as isize);
        ctx.hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        let mut was_cap_vis = cur_cfg.capture_visible;
        let _ = SetWindowDisplayAffinity(
            hwnd,
            if was_cap_vis {
                WDA_NONE
            } else {
                WDA_EXCLUDEFROMCAPTURE
            },
        );
        let mut visible = cur_cfg.style != "off";
        let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });

        let mem_dc = CreateCompatibleDC(None);
        let Some((mut hbmp, mut old_obj, mut bits_ptr)) = create_dib_surface(mem_dc, cur_w, cur_h)
        else {
            ctx.hwnd_slot.store(0, Ordering::Release);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(wnd_ptr));
            return;
        };

        let mut t = 0.0f32;
        let mut flash_age: Option<f32> = None;
        let mut spin_boost = 0.0f32;
        let mut idle_since = Instant::now();
        let mut dim_mul = 1.0f32;
        let mut was_ct = want_initial_ct;
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while ctx.running.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let st = &mut *wnd_ptr;

            let gen = ctx.cfg_gen.load(Ordering::Acquire);
            if gen != last_gen {
                last_gen = gen;
                let prev_pos_cfg = (cur_cfg.pos_x, cur_cfg.pos_y, cur_cfg.position.clone());
                if let Ok(guard) = ctx.config.read() {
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
                        st.cur_w = cur_w;
                        st.cur_h = cur_h;
                    } else {
                        break;
                    }
                }
                st.free_move = cur_cfg.free_move;
                st.physics = cur_cfg.physics;
                if (cur_cfg.pos_x, cur_cfg.pos_y, cur_cfg.position.clone()) != prev_pos_cfg
                    || !cur_cfg.free_move
                {
                    let (wl, wt, wr, wb) = win32::work_area_rect();
                    let (nx, ny) = compute_position(&cur_cfg, wl, wt, wr, wb, cur_w, cur_h);
                    st.pos_f = (nx as f32, ny as f32);
                    st.vel_f = (0.0, 0.0);
                }

                let want_visible = cur_cfg.style != "off";
                if want_visible != visible {
                    visible = want_visible;
                    let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                }
                if cur_cfg.capture_visible != was_cap_vis {
                    was_cap_vis = cur_cfg.capture_visible;
                    let _ = SetWindowDisplayAffinity(
                        hwnd,
                        if was_cap_vis {
                            WDA_NONE
                        } else {
                            WDA_EXCLUDEFROMCAPTURE
                        },
                    );
                }
            }

            if let Ok(mut f) = ctx.flick_impulse.lock() {
                if let Some((vx, vy)) = f.take() {
                    st.vel_f = (vx, vy);
                    idle_since = Instant::now();
                }
            }

            let want_ct = ctx.force_click_through.load(Ordering::SeqCst)
                || cur_cfg.style == "off"
                || !cur_cfg.free_move;
            if want_ct != was_ct {
                was_ct = want_ct;
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let next_ex = if want_ct {
                    ex | WS_EX_TRANSPARENT.0 as i32
                } else {
                    ex & !(WS_EX_TRANSPARENT.0 as i32)
                };
                if next_ex != ex {
                    let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex);
                }
            }

            let moving = cur_cfg.physics
                && !st.dragging
                && (st.vel_f.0.abs() > 0.5 || st.vel_f.1.abs() > 0.5 || cur_cfg.gravity > 0.001);
            let render_fps = if moving || st.dragging || flash_age.is_some() {
                60
            } else {
                cur_cfg.fps.max(15)
            };
            let dt = 1.0 / (render_fps as f32);

            if moving {
                let (wl, wt, wr, wb) = win32::work_area_rect();
                let min_x = wl as f32;
                let min_y = wt as f32;
                let max_x = (wr - cur_w).max(wl) as f32;
                let max_y = (wb - cur_h).max(wt) as f32;
                let bounce = cur_cfg.bounciness.clamp(0.3, 0.95);
                let fric = cur_cfg.friction.clamp(0.92, 0.995).powf(dt * 60.0);

                st.vel_f.1 += cur_cfg.gravity.clamp(0.0, 2.0) * 1600.0 * dt;
                st.pos_f.0 += st.vel_f.0 * dt;
                st.pos_f.1 += st.vel_f.1 * dt;
                st.vel_f.0 *= fric;
                st.vel_f.1 *= fric;

                let mut bounced_speed = 0.0f32;
                if st.pos_f.0 <= min_x {
                    st.pos_f.0 = min_x;
                    bounced_speed = bounced_speed.max(st.vel_f.0.abs());
                    st.vel_f.0 = st.vel_f.0.abs() * bounce;
                } else if st.pos_f.0 >= max_x {
                    st.pos_f.0 = max_x;
                    bounced_speed = bounced_speed.max(st.vel_f.0.abs());
                    st.vel_f.0 = -st.vel_f.0.abs() * bounce;
                }
                if st.pos_f.1 <= min_y {
                    st.pos_f.1 = min_y;
                    bounced_speed = bounced_speed.max(st.vel_f.1.abs());
                    st.vel_f.1 = st.vel_f.1.abs() * bounce;
                } else if st.pos_f.1 >= max_y {
                    st.pos_f.1 = max_y;
                    bounced_speed = bounced_speed.max(st.vel_f.1.abs());
                    st.vel_f.1 = -st.vel_f.1.abs() * bounce;
                }

                if bounced_speed > 85.0 {
                    if cur_cfg.action_flash {
                        flash_age = Some(0.0);
                    }
                    spin_boost = 1.8;
                }

                let at_rest = if cur_cfg.gravity <= 0.001 {
                    st.vel_f.0.hypot(st.vel_f.1) < 14.0
                } else {
                    (st.pos_f.1 - max_y).abs() < 1.5
                        && st.vel_f.0.abs() < 14.0
                        && st.vel_f.1.abs() < 28.0
                };
                if at_rest {
                    st.vel_f = (0.0, 0.0);
                    if cur_cfg.gravity > 0.001 {
                        st.pos_f.1 = max_y;
                    }
                    st.pending_save_pos =
                        Some((st.pos_f.0.round() as i32, st.pos_f.1.round() as i32));
                }
            }

            if let Some((sx, sy)) = st.pending_save_pos.take() {
                if cur_cfg.free_move {
                    cur_cfg.pos_x = Some(sx);
                    cur_cfg.pos_y = Some(sy);
                    if let Ok(mut guard) = ctx.config.write() {
                        guard.pos_x = Some(sx);
                        guard.pos_y = Some(sy);
                    }
                    if ctx.persist {
                        let snapshot = ctx.config.read().map(|c| c.clone()).ok();
                        if let Some(cfg_s) = snapshot {
                            save_config(&cfg_s);
                        }
                    }
                }
            }

            let pos_x = st.pos_f.0.round() as i32;
            let pos_y = st.pos_f.1.round() as i32;
            if let Ok(mut b) = ctx.bounds.lock() {
                *b = (pos_x, pos_y, cur_w, cur_h);
            }

            let fl = ctx.flash_epoch.load(Ordering::Acquire);
            if fl != last_flash {
                last_flash = fl;
                if cur_cfg.action_flash {
                    flash_age = Some(0.0);
                }
                idle_since = Instant::now();
            }

            let now_ms = ctx.origin_instant.elapsed().as_millis() as u64;
            let p_until = ctx.preview_until_ms.load(Ordering::Acquire);
            let previewing = now_ms < p_until;
            let eff_mode = if previewing {
                ctx.preview_mode.load(Ordering::Acquire)
            } else {
                ctx.mode.load(Ordering::Relaxed)
            };

            if eff_mode != STATE_IDLE || previewing || flash_age.is_some() || st.dragging || moving {
                idle_since = Instant::now();
                dim_mul = 1.0;
            } else if idle_since.elapsed() > Duration::from_secs(3) {
                let target_eff = cur_cfg
                    .opacity
                    .clamp(0.2, 1.0)
                    .min(cur_cfg.idle_dim.clamp(0.1, 1.0))
                    .max(0.1);
                let target_mul = target_eff / cur_cfg.opacity.clamp(0.2, 1.0);
                dim_mul += (target_mul - dim_mul) * (dt * 3.5).clamp(0.0, 1.0);
            } else {
                dim_mul = 1.0;
            }

            if visible {
                let byte_len = (cur_w * cur_h * 4) as usize;
                let pixels = std::slice::from_raw_parts_mut(bits_ptr, byte_len);
                let rec_on = ctx.recording_pulse.load(Ordering::Relaxed);
                let render_cfg = if rec_on && eff_mode == STATE_IDLE {
                    let mut rc = cur_cfg.clone();
                    let pulse = 0.5 + 0.5 * (t * 4.5).sin();
                    let r = 240;
                    let g = (28.0 + pulse * 45.0) as u8;
                    let b = (48.0 + pulse * 35.0) as u8;
                    rc.state_colors.idle = Some(format!("#{r:02X}{g:02X}{b:02X}"));
                    rc.speed = (rc.speed * 1.45).clamp(0.2, 3.0);
                    Some(rc)
                } else {
                    None
                };
                render_overlay_frame(
                    pixels,
                    cur_w,
                    cur_h,
                    render_cfg.as_ref().unwrap_or(&cur_cfg),
                    eff_mode,
                    t,
                    flash_age,
                );

                let dst_pos = POINT { x: pos_x, y: pos_y };
                let src_pos = POINT { x: 0, y: 0 };
                let win_size = SIZE {
                    cx: cur_w,
                    cy: cur_h,
                };
                let eff_opacity = (cur_cfg.opacity.clamp(0.2, 1.0) * dim_mul).clamp(0.05, 1.0);
                let const_alpha = (eff_opacity * 255.0).round() as u8;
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

            if let Some(age) = flash_age {
                let next_age = age + dt;
                flash_age = if next_age < FLASH_DURATION_S {
                    Some(next_age)
                } else {
                    None
                };
            }
            if spin_boost > 0.0 {
                spin_boost = (spin_boost - dt * 3.0).max(0.0);
            }
            t += dt * (1.0 + spin_boost);
            thread::sleep(Duration::from_millis((1000 / render_fps) as u64));
        }

        ctx.hwnd_slot.store(0, Ordering::Release);
        ctx.dragging_flag.store(false, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(wnd_ptr));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_handle(cfg: OverlayConfig) -> OverlayHandle {
        OverlayHandle {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            running: Arc::new(AtomicBool::new(false)),
            recording_pulse: Arc::new(AtomicBool::new(false)),
            config: Arc::new(RwLock::new(cfg)),
            cfg_gen: Arc::new(AtomicU64::new(1)),
            flash_epoch: Arc::new(AtomicU64::new(0)),
            preview_mode: Arc::new(AtomicU8::new(STATE_IDLE)),
            preview_until_ms: Arc::new(AtomicU64::new(0)),
            origin_instant: Instant::now(),
            force_click_through: Arc::new(AtomicBool::new(false)),
            dragging_flag: Arc::new(AtomicBool::new(false)),
            bounds: Arc::new(Mutex::new((0, 0, BASE_W, BASE_H))),
            flick_impulse: Arc::new(Mutex::new(None)),
            right_click_cb: Arc::new(Mutex::new(None)),
            persist: false,
        }
    }

    #[test]
    fn hex_normalization_works() {
        assert_eq!(normalize_hex_color("#ff00aa"), Some("#FF00AA".to_string()));
        assert_eq!(normalize_hex_color(" 00ffcc "), Some("#00FFCC".to_string()));
        assert_eq!(normalize_hex_color(""), None);
        assert_eq!(normalize_hex_color("#xyz123"), None);
        assert_eq!(normalize_hex_color("#12345"), None);
    }

    #[test]
    fn overlay_patch_state_colors_presets_and_validation() {
        let handle = test_handle(OverlayConfig::from_defaults());

        assert!(handle
            .update_config(OverlayPatch {
                style: Some("invalid_style".to_string()),
                ..Default::default()
            })
            .is_err());

        assert!(handle
            .update_config(OverlayPatch {
                fps: Some(45),
                ..Default::default()
            })
            .is_err());

        let ok = handle
            .update_config(OverlayPatch {
                style: Some("RADAR".to_string()),
                reactive_preset: Some("combat".to_string()),
                state_colors: Some(StateColorsPatch {
                    idle: Some(Some("#00a8ff".to_string())),
                    acting: Some(Some("#ff2442".to_string())),
                    ..Default::default()
                }),
                position: Some("top-center".to_string()),
                margin_x: Some(250),
                scale: Some(2.5),
                opacity: Some(0.05),
                fps: Some(60),
                speed: Some(1.8),
                glow: Some(1.5),
                save_preset: Some("My Combat".to_string()),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(ok.style, "radar");
        assert_eq!(ok.reactive_preset, "combat");
        assert_eq!(ok.state_colors.idle.as_deref(), Some("#00A8FF"));
        assert_eq!(ok.state_colors.acting.as_deref(), Some("#FF2442"));
        assert_eq!(ok.position, "top-center");
        assert_eq!(ok.margin_x, 200);
        assert!((ok.scale - 1.5).abs() < 1e-5);
        assert!((ok.opacity - 0.2).abs() < 1e-5);
        assert_eq!(ok.fps, 60);
        assert!(ok.presets.contains_key("My Combat"));

        // Reset defaults keeps presets, restores visual knobs
        let reset = handle
            .update_config(OverlayPatch {
                reset: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(reset.style, "jarvis");
        assert_eq!(reset.reactive_preset, "theme");
        assert_eq!(reset.state_colors.idle, None);
        assert!(reset.presets.contains_key("My Combat"));

        // Load and delete named preset
        let loaded = handle
            .update_config(OverlayPatch {
                load_preset: Some("My Combat".to_string()),
                delete_preset: Some("My Combat".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(loaded.style, "radar");
        assert_eq!(loaded.reactive_preset, "combat");
        assert!(!loaded.presets.contains_key("My Combat"));
    }

    #[test]
    fn all_8_styles_themes_and_reactive_presets_render_cleanly() {
        for scale in [0.6f32, 1.0, 1.5] {
            let w = (BASE_W as f32 * scale).round() as i32;
            let h = (BASE_H as f32 * scale).round() as i32;
            let mut buf = vec![0u8; (w * h * 4) as usize];
            for style in STYLES {
                for theme in THEMES {
                    let mut cfg = OverlayConfig::from_defaults();
                    cfg.style = style.to_string();
                    cfg.theme = theme.to_string();
                    cfg.scale = scale;
                    render_overlay_frame(&mut buf, w, h, &cfg, STATE_ACTING, 0.5, Some(0.1));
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

        // Verify reactive presets resolve distinct palettes
        let mut cfg = OverlayConfig::from_defaults();
        cfg.reactive_preset = "combat".to_string();
        let p_idle = resolve_palette(&cfg, STATE_IDLE, 0.0);
        let p_act = resolve_palette(&cfg, STATE_ACTING, 0.0);
        assert!(p_idle.mid.2 > p_idle.mid.0); // electric blue idle
        assert!(p_act.mid.0 > p_act.mid.2); // crimson red acting
    }

    #[test]
    fn v24_zero_approval_and_physics_clamping() {
        let def = OverlayConfig::from_defaults();
        assert_eq!(def.policy_mode, "auto");
        assert!(!def.confirm_high_impact);
        assert!(def.never_ask_approval);
        assert!(def.free_move);
        assert!(def.physics);
        assert!((def.bounciness - 0.78).abs() < 1e-5);
        assert!((def.friction - 0.985).abs() < 1e-5);
        assert!((def.gravity - 0.0).abs() < 1e-5);
        assert!(!def.capture_visible);

        let handle = OverlayHandle::disabled();
        let clamped = handle
            .update_config(OverlayPatch {
                free_move: Some(true),
                pos_x: Some(320),
                pos_y: Some(180),
                physics: Some(true),
                bounciness: Some(5.0),
                friction: Some(0.1),
                gravity: Some(9.0),
                never_ask_approval: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(clamped.free_move);
        assert_eq!(clamped.pos_x, Some(320));
        assert_eq!(clamped.pos_y, Some(180));
        assert!((clamped.bounciness - 0.95).abs() < 1e-5);
        assert!((clamped.friction - 0.92).abs() < 1e-5);
        assert!((clamped.gravity - 2.0).abs() < 1e-5);
        assert!(clamped.never_ask_approval);
    }
}
