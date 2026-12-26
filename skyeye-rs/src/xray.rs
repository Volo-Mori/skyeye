use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MBUTTON, VK_SHIFT};

use crate::annotate::XrayOverlay;
use crate::state::AppState;
use crate::win32;

#[derive(Clone)]
pub struct XrayHandle {
    state: Arc<AppState>,
    running: Arc<AtomicBool>,
}

impl XrayHandle {
    pub fn spawn(state: Arc<AppState>) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let st = Arc::clone(&state);
        let run = Arc::clone(&running);
        let _ = thread::Builder::new()
            .name("skyeye-xray".to_string())
            .spawn(move || xray_loop(st, run));
        Self { state, running }
    }

    pub fn set_enabled(&self, enabled: bool) -> bool {
        let prev = self.state.xray_enabled.swap(enabled, Ordering::SeqCst);
        if !enabled {
            self.state.annotate.set_xray(None);
        }
        if prev != enabled {
            self.state
                .emit_event("xray_state", json!({ "enabled": enabled }));
        }
        enabled
    }

    pub fn toggle(&self) -> bool {
        let next = !self.state.xray_enabled.load(Ordering::SeqCst);
        self.set_enabled(next)
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        self.state.annotate.set_xray(None);
    }
}

fn is_vk_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

pub fn build_act_step_json(
    rect: [i32; 4],
    cursor: (i32, i32),
    window: &str,
    name: &str,
    control_type: &str,
    automation_id: &str,
) -> serde_json::Value {
    let cx = if rect[2] > 0 { rect[0] + rect[2] / 2 } else { cursor.0 };
    let cy = if rect[3] > 0 { rect[1] + rect[3] / 2 } else { cursor.1 };
    json!({
        "op": "click",
        "x": cx,
        "y": cy,
        "window": window,
        "name": name,
        "control_type": control_type,
        "automation_id": automation_id,
    })
}

fn xray_loop(state: Arc<AppState>, running: Arc<AtomicBool>) {
    let mut last_sig = String::new();
    let mut last_overlay: Option<XrayOverlay> = None;
    let mut copied_until: Option<Instant> = None;
    let mut was_copy_combo = false;
    let mut was_mbutton = false;

    let mut was_enabled = false;
    while running.load(Ordering::Acquire) {
        let on = state.xray_enabled.load(Ordering::SeqCst);
        if !on {
            if was_enabled {
                state.annotate.set_xray(None);
                was_enabled = false;
            }
            last_sig.clear();
            was_copy_combo = false;
            was_mbutton = false;
            thread::sleep(Duration::from_millis(80));
            continue;
        }
        was_enabled = true;

        let (cx, cy) = win32::get_cursor_pos();
        if let Some(info) = state.uia.element_at_point_blocking(cx, cy) {
            if !info.own_window {
                let sig = format!(
                    "{:?}|{}|{}|{}",
                    info.rect, info.name, info.control_type, info.window
                );
                let now = Instant::now();
                let copied_active = copied_until.map(|t| t > now).unwrap_or(false);
                let ov = XrayOverlay {
                    rect: info.rect,
                    cursor: (cx, cy),
                    name: info.name.clone(),
                    control_type: info.control_type.clone(),
                    automation_id: info.automation_id.clone(),
                    window: info.window.clone(),
                    password: info.password,
                    copied_until: if copied_active { copied_until } else { None },
                };
                if sig != last_sig || copied_active {
                    state.annotate.set_xray(Some(ov.clone()));
                }
                if sig != last_sig {
                    let payload = json!({
                        "name": info.name,
                        "control_type": info.control_type,
                        "automation_id": info.automation_id,
                        "window": info.window,
                        "rect": info.rect,
                        "x": info.x,
                        "y": info.y,
                        "password": info.password,
                        "copied": false,
                    });
                    if let Ok(mut g) = state.xray_last.lock() {
                        *g = Some(payload.clone());
                    }
                    state.emit_event("xray", payload);
                    last_sig = sig;
                }
                last_overlay = Some(ov);
            }
        }

        let copy_combo = is_vk_down(VK_CONTROL.0 as i32)
            && is_vk_down(VK_SHIFT.0 as i32)
            && is_vk_down(0x43); // 'C'
        let mbutton = is_vk_down(VK_MBUTTON.0 as i32);
        let trigger = (copy_combo && !was_copy_combo) || (mbutton && !was_mbutton);
        was_copy_combo = copy_combo;
        was_mbutton = mbutton;

        if trigger {
            if let Some(ref cur) = last_overlay {
                let step = build_act_step_json(
                    cur.rect,
                    cur.cursor,
                    &cur.window,
                    &cur.name,
                    &cur.control_type,
                    &cur.automation_id,
                );
                let txt = serde_json::to_string_pretty(&step).unwrap_or_else(|_| step.to_string());
                if win32::set_clipboard_text(&txt) {
                    let until = Instant::now() + Duration::from_millis(750);
                    copied_until = Some(until);
                    let mut flash_ov = cur.clone();
                    flash_ov.copied_until = Some(until);
                    state.annotate.set_xray(Some(flash_ov));
                    let payload = json!({
                        "name": cur.name,
                        "control_type": cur.control_type,
                        "automation_id": cur.automation_id,
                        "window": cur.window,
                        "rect": cur.rect,
                        "x": step["x"],
                        "y": step["y"],
                        "password": cur.password,
                        "copied": true,
                        "act_json": step,
                    });
                    if let Ok(mut g) = state.xray_last.lock() {
                        *g = Some(payload.clone());
                    }
                    state.emit_event("xray", payload);
                }
            }
        }

        thread::sleep(Duration::from_millis(55));
    }
}
