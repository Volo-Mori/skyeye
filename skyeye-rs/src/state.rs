use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{Notify, broadcast};

use crate::annotate::AnnotateHandle;
use crate::hud_card::HudCardHandle;
use crate::journal::JournalHandle;
use crate::overlay::OverlayHandle;
use crate::policy::LoopGuard;
use crate::uia::UiaHandle;

pub struct AppState {
    pub port: u16,
    pub auth_token: String,
    pub paused: AtomicBool,
    pub pause_reason: Mutex<String>,
    pub acting: AtomicBool,
    pub dragging_orb: Arc<AtomicBool>,
    pub physical_takeover: AtomicBool,
    pub policy_mode: Mutex<String>,
    pub confirm_high_impact: AtomicBool,
    pub never_ask_approval: AtomicBool,
    pub xray_enabled: AtomicBool,
    pub xray_last: Mutex<Option<serde_json::Value>>,
    pub macro_recording: AtomicBool,
    pub radial_open: AtomicBool,
    pub launch_at_startup: AtomicBool,
    pub frame_seq: AtomicU64,
    pub screen_w: i32,
    pub screen_h: i32,
    pub last_diff_pct: Mutex<f64>,
    pub last_diff_bbox: Mutex<Option<[i32; 4]>>,
    pub last_change_ts: Mutex<Option<f64>>,
    pub last_thumb: Mutex<Option<Vec<u8>>>,
    pub uia: UiaHandle,
    pub overlay: OverlayHandle,
    pub annotate: AnnotateHandle,
    pub hud_card: HudCardHandle,
    pub journal: JournalHandle,
    pub loop_guard: Mutex<LoopGuard>,
    pub events: broadcast::Sender<serde_json::Value>,
    pub uia_engine: String,
    pub shutdown: Notify,
}

impl AppState {
    pub fn new(
        port: u16,
        auth_token: String,
        screen: (i32, i32),
        uia: UiaHandle,
        ui_handles: (OverlayHandle, AnnotateHandle, HudCardHandle),
        journal: JournalHandle,
    ) -> Self {
        let (screen_w, screen_h) = screen;
        let (overlay, annotate, hud_card) = ui_handles;
        let cfg = overlay.get_config();
        let (events, _) = broadcast::channel(128);
        let startup = crate::win32::is_launch_at_startup();
        Self {
            port,
            auth_token,
            paused: AtomicBool::new(false),
            pause_reason: Mutex::new(String::new()),
            acting: AtomicBool::new(false),
            dragging_orb: Arc::new(AtomicBool::new(false)),
            physical_takeover: AtomicBool::new(cfg.physical_takeover),
            policy_mode: Mutex::new(cfg.policy_mode.clone()),
            confirm_high_impact: AtomicBool::new(cfg.confirm_high_impact),
            never_ask_approval: AtomicBool::new(cfg.never_ask_approval),
            xray_enabled: AtomicBool::new(false),
            xray_last: Mutex::new(None),
            macro_recording: AtomicBool::new(false),
            radial_open: AtomicBool::new(false),
            launch_at_startup: AtomicBool::new(startup),
            frame_seq: AtomicU64::new(0),
            screen_w,
            screen_h,
            last_diff_pct: Mutex::new(0.0),
            last_diff_bbox: Mutex::new(None),
            last_change_ts: Mutex::new(None),
            last_thumb: Mutex::new(None),
            uia,
            overlay,
            annotate,
            hud_card,
            journal,
            loop_guard: Mutex::new(LoopGuard::new()),
            events,
            uia_engine: "rust-uia8-v3".to_string(),
            shutdown: Notify::new(),
        }
    }

    pub fn emit_event(&self, kind: &str, mut data: serde_json::Value) {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Some(obj) = data.as_object_mut() {
            obj.insert("type".to_string(), serde_json::json!(kind));
            obj.insert("ts_ms".to_string(), serde_json::json!(ts_ms));
            let _ = self.events.send(data);
        } else {
            let _ = self.events.send(serde_json::json!({
                "type": kind,
                "ts_ms": ts_ms,
                "data": data,
            }));
        }
    }

    pub fn get_policy_mode(&self) -> String {
        self.policy_mode
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "auto".to_string())
    }

    pub fn sync_overlay_policy(&self) {
        let cfg = self.overlay.get_config();
        self.physical_takeover
            .store(cfg.physical_takeover, Ordering::SeqCst);
        self.confirm_high_impact
            .store(cfg.confirm_high_impact, Ordering::SeqCst);
        self.never_ask_approval
            .store(cfg.never_ask_approval, Ordering::SeqCst);
        self.annotate.set_capture_visible(cfg.capture_visible);
        if let Ok(mut pm) = self.policy_mode.lock() {
            *pm = cfg.policy_mode;
        }
    }

    pub fn set_paused(&self, reason: String) {
        self.paused.store(true, Ordering::SeqCst);
        if let Ok(mut r) = self.pause_reason.lock() {
            *r = reason.clone();
        }
        self.overlay.set_mode("paused");
        self.emit_event("state", serde_json::json!({ "paused": true, "reason": reason }));
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        if let Ok(mut r) = self.pause_reason.lock() {
            r.clear();
        }
        self.overlay.set_mode("idle");
        self.emit_event("state", serde_json::json!({ "paused": false, "reason": "" }));
    }

    pub fn status_json(&self) -> serde_json::Value {
        let (cx, cy) = crate::win32::get_cursor_pos();
        let pause_reason = self
            .pause_reason
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let last_diff_pct = self.last_diff_pct.lock().map(|v| *v).unwrap_or(0.0);
        let last_diff_bbox = self.last_diff_bbox.lock().ok().and_then(|b| *b);
        let last_change_age_s = self.last_change_ts.lock().ok().and_then(|opt| {
            opt.map(|ts| {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(ts);
                ((now - ts) * 100.0).round() / 100.0
            })
        });

        let paused = self.paused.load(Ordering::SeqCst);
        let paused_by_user = paused && pause_reason == "paused_by_user";
        serde_json::json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "paused": paused,
            "paused_by_user": paused_by_user,
            "pause_reason": pause_reason,
            "acting": self.acting.load(Ordering::SeqCst),
            "physical_takeover": self.physical_takeover.load(Ordering::SeqCst),
            "policy_mode": self.get_policy_mode(),
            "confirm_high_impact": self.confirm_high_impact.load(Ordering::SeqCst),
            "never_ask_approval": self.never_ask_approval.load(Ordering::SeqCst),
            "xray_enabled": self.xray_enabled.load(Ordering::SeqCst),
            "macro_recording": self.macro_recording.load(Ordering::SeqCst),
            "launch_at_startup": self.launch_at_startup.load(Ordering::SeqCst),
            "fps": 0.0,
            "capture_mode": "on_demand",
            "frame_seq": self.frame_seq.load(Ordering::SeqCst),
            "screen": [self.screen_w, self.screen_h],
            "cursor": [cx, cy],
            "uia_engine": self.uia_engine,
            "last_diff_pct": last_diff_pct,
            "last_diff_bbox": last_diff_bbox,
            "last_change_age_s": last_change_age_s,
        })
    }
}
