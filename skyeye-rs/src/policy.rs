use std::time::{Duration, Instant};

use serde_json::Value;

use crate::capture;

pub fn is_side_effect_op(op: &str) -> bool {
    matches!(
        op,
        "launch"
            | "focus_window"
            | "close_window"
            | "click"
            | "double_click"
            | "right_click"
            | "move"
            | "type"
            | "hotkey"
            | "click_id"
    )
}

pub fn is_high_impact_op(op: &str, act: &Value) -> bool {
    if matches!(op, "close_window" | "launch") {
        return true;
    }
    if op == "hotkey" {
        let mut has_alt = false;
        let mut has_f4 = false;
        if let Some(arr) = act.get("keys").and_then(|v| v.as_array()) {
            for k in arr.iter().filter_map(|x| x.as_str()) {
                let kl = k.trim().to_ascii_lowercase();
                if kl == "alt" || kl == "menu" {
                    has_alt = true;
                } else if kl == "f4" {
                    has_f4 = true;
                }
            }
        } else if let Some(combo) = act.get("combo").and_then(|v| v.as_str()) {
            for k in combo.split('+') {
                let kl = k.trim().to_ascii_lowercase();
                if kl == "alt" || kl == "menu" {
                    has_alt = true;
                } else if kl == "f4" {
                    has_f4 = true;
                }
            }
        }
        return has_alt && has_f4;
    }
    false
}

pub fn action_target_signature(
    op: &str,
    act: &Value,
    default_window: &str,
    default_hwnd: isize,
) -> String {
    match op {
        "click" | "double_click" | "right_click" | "move" => {
            let x = act.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
            let y = act.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
            format!("{op}:{x},{y}")
        }
        "click_id" => {
            let id = act
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| act.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string()))
                .unwrap_or_default();
            format!("click_id:{id}")
        }
        "launch" => {
            let app = act
                .get("path")
                .or_else(|| act.get("app"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("launch:{}", app.trim().to_ascii_lowercase())
        }
        "focus_window" | "close_window" => {
            let hwnd = act
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .map(|v| v as isize)
                .unwrap_or(default_hwnd);
            let win = act
                .get("window")
                .and_then(|v| v.as_str())
                .unwrap_or(default_window);
            format!("{op}:{hwnd}:{}", win.trim().to_ascii_lowercase())
        }
        "type" => {
            let len = act
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.chars().count())
                .unwrap_or(0);
            format!("type:chars={len}")
        }
        "hotkey" => {
            let keys = if let Some(arr) = act.get("keys").and_then(|v| v.as_array()) {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>()
                    .join("+")
            } else {
                act.get("combo")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            };
            format!("hotkey:{keys}")
        }
        _ => op.to_string(),
    }
}

pub fn human_action_summary(op: &str, act: &Value, default_window: &str) -> String {
    match op {
        "click" | "double_click" | "right_click" | "move" => {
            let x = act.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
            let y = act.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
            format!("{op} @ ({x}, {y})")
        }
        "click_id" => {
            let id = act.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            format!("click_id [{id}]")
        }
        "launch" => {
            let app = act
                .get("path")
                .or_else(|| act.get("app"))
                .and_then(|v| v.as_str())
                .unwrap_or("app");
            format!("launch {app}")
        }
        "focus_window" | "close_window" => {
            let w = act
                .get("window")
                .and_then(|v| v.as_str())
                .unwrap_or(default_window);
            format!("{op} \"{w}\"")
        }
        "type" => {
            let n = act
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.chars().count())
                .unwrap_or(0);
            format!("type ({n} chars)")
        }
        "hotkey" => {
            let k = if let Some(arr) = act.get("keys").and_then(|v| v.as_array()) {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("+")
            } else {
                act.get("combo")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            format!("hotkey [{k}]")
        }
        _ => op.to_string(),
    }
}

pub struct LoopGuard {
    last_sig: String,
    streak: u8,
    window_start: Option<Instant>,
    baseline_thumb: Option<Vec<u8>>,
}

impl LoopGuard {
    pub fn new() -> Self {
        Self {
            last_sig: String::new(),
            streak: 0,
            window_start: None,
            baseline_thumb: None,
        }
    }

    /// Returns true if the exact same `(op, target)` ran 3 consecutive times within 10s with no frame delta.
    pub fn check_and_record(&mut self, op: &str, sig: &str) -> bool {
        if !is_side_effect_op(op) {
            return false;
        }
        let now = Instant::now();
        let within_window = self
            .window_start
            .map(|t| now.duration_since(t) <= Duration::from_secs(10))
            .unwrap_or(false);

        if self.last_sig == sig && within_window {
            self.streak = self.streak.saturating_add(1);
            if self.streak == 2 {
                self.baseline_thumb = capture::capture_bgra(0)
                    .ok()
                    .map(|f| capture::luma_thumb(&f, 8));
                return false;
            }
            if self.streak >= 3 {
                let cur_thumb = capture::capture_bgra(0)
                    .ok()
                    .map(|f| capture::luma_thumb(&f, 8));
                let no_change = match (&self.baseline_thumb, &cur_thumb) {
                    (Some(prev), Some(cur)) => capture::diff_pct(prev, cur) < 0.25,
                    _ => true,
                };
                if no_change {
                    self.streak = 0;
                    self.baseline_thumb = None;
                    return true;
                }
                self.baseline_thumb = cur_thumb;
                self.streak = 1;
                self.window_start = Some(now);
                return false;
            }
            return false;
        }

        self.last_sig = sig.to_string();
        self.streak = 1;
        self.window_start = Some(now);
        self.baseline_thumb = None;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn high_impact_detection_works() {
        assert!(is_high_impact_op("close_window", &json!({})));
        assert!(is_high_impact_op("launch", &json!({"app": "notepad"})));
        assert!(is_high_impact_op("hotkey", &json!({"keys": ["alt", "f4"]})));
        assert!(is_high_impact_op("hotkey", &json!({"combo": "Alt+F4"})));
        assert!(!is_high_impact_op("hotkey", &json!({"keys": ["ctrl", "c"]})));
        assert!(!is_high_impact_op("click", &json!({"x": 10, "y": 20})));
    }
}
