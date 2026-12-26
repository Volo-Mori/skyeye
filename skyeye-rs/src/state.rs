use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Notify;

use crate::overlay::OverlayHandle;
use crate::uia::UiaHandle;

pub struct AppState {
    pub port: u16,
    pub auth_token: String,
    pub paused: AtomicBool,
    pub pause_reason: Mutex<String>,
    pub acting: AtomicBool,
    pub frame_seq: AtomicU64,
    pub screen_w: i32,
    pub screen_h: i32,
    pub last_diff_pct: Mutex<f64>,
    pub last_diff_bbox: Mutex<Option<[i32; 4]>>,
    pub last_change_ts: Mutex<Option<f64>>,
    pub last_thumb: Mutex<Option<Vec<u8>>>,
    pub uia: UiaHandle,
    pub overlay: OverlayHandle,
    pub uia_engine: String,
    pub shutdown: Notify,
}

impl AppState {
    pub fn new(
        port: u16,
        auth_token: String,
        screen_w: i32,
        screen_h: i32,
        uia: UiaHandle,
        overlay: OverlayHandle,
    ) -> Self {
        Self {
            port,
            auth_token,
            paused: AtomicBool::new(false),
            pause_reason: Mutex::new(String::new()),
            acting: AtomicBool::new(false),
            frame_seq: AtomicU64::new(0),
            screen_w,
            screen_h,
            last_diff_pct: Mutex::new(0.0),
            last_diff_bbox: Mutex::new(None),
            last_change_ts: Mutex::new(None),
            last_thumb: Mutex::new(None),
            uia,
            overlay,
            uia_engine: "rust-uia8-v2".to_string(),
            shutdown: Notify::new(),
        }
    }

    pub fn set_paused(&self, reason: String) {
        self.paused.store(true, Ordering::SeqCst);
        if let Ok(mut r) = self.pause_reason.lock() {
            *r = reason;
        }
        self.overlay.set_mode("paused");
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        if let Ok(mut r) = self.pause_reason.lock() {
            r.clear();
        }
        self.overlay.set_mode("idle");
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

        serde_json::json!({
            "ok": true,
            "paused": self.paused.load(Ordering::SeqCst),
            "pause_reason": pause_reason,
            "acting": self.acting.load(Ordering::SeqCst),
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
