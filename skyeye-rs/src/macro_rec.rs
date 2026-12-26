use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN,
};

use crate::state::AppState;
use crate::win32;

const MAX_MACRO_BYTES: u64 = 64 * 1024;
const MAX_STEPS: usize = 500;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MacroStep {
    Click {
        button: String,
        x: i32,
        y: i32,
        #[serde(default)]
        window: String,
        #[serde(default)]
        rel_x: f32,
        #[serde(default)]
        rel_y: f32,
        #[serde(default)]
        uia_name: String,
        #[serde(default)]
        uia_type: String,
        #[serde(default)]
        delay_ms: u64,
    },
    Type {
        text: String,
        #[serde(default)]
        delay_ms: u64,
    },
    Hotkey {
        keys: Vec<String>,
        #[serde(default)]
        delay_ms: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MacroFile {
    pub name: String,
    #[serde(default = "default_macro_version")]
    pub version: u32,
    #[serde(default)]
    pub created_ms: u64,
    pub steps: Vec<MacroStep>,
}

fn default_macro_version() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize)]
pub struct MacroSummary {
    pub name: String,
    pub steps: usize,
    pub created_ms: u64,
}

enum RawHookEvent {
    MouseClick {
        button: &'static str,
        x: i32,
        y: i32,
        dt_ms: u64,
    },
    KeyDown {
        vk: u32,
        scan: u32,
        dt_ms: u64,
    },
}

struct HookGlobals {
    tx: Mutex<Option<mpsc::Sender<RawHookEvent>>>,
    last_ts: Mutex<Option<Instant>>,
}

static HOOK_STATE: OnceLock<HookGlobals> = OnceLock::new();

fn hook_globals() -> &'static HookGlobals {
    HOOK_STATE.get_or_init(|| HookGlobals {
        tx: Mutex::new(None),
        last_ts: Mutex::new(None),
    })
}

fn take_dt_ms() -> u64 {
    let now = Instant::now();
    if let Ok(mut g) = hook_globals().last_ts.lock() {
        let prev = g.replace(now);
        prev.map(|p| (now.duration_since(p).as_millis() as u64).clamp(15, 3000))
            .unwrap_or(80)
    } else {
        80
    }
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        // Ignore SkyEye injected synthetic clicks (LLMHF_INJECTED = 0x01)
        if (info.flags & 0x01) == 0 {
            let msg = wparam.0 as u32;
            let button = match msg {
                WM_LBUTTONDOWN => Some("left"),
                WM_RBUTTONDOWN => Some("right"),
                WM_MBUTTONDOWN => Some("middle"),
                _ => None,
            };
            if let Some(btn) = button {
                let dt_ms = take_dt_ms();
                if let Ok(g) = hook_globals().tx.lock() {
                    if let Some(ref tx) = *g {
                        let _ = tx.send(RawHookEvent::MouseClick {
                            button: btn,
                            x: info.pt.x,
                            y: info.pt.y,
                            dt_ms,
                        });
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn ll_kbd_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            // Ignore SkyEye injected keys (LLKHF_INJECTED = 0x10)
            if (info.flags.0 & 0x10) == 0 {
                let vk = info.vkCode;
                let is_mod_only = matches!(
                    vk as u16,
                    x if x == VK_SHIFT.0
                        || x == VK_LSHIFT.0
                        || x == VK_RSHIFT.0
                        || x == VK_CONTROL.0
                        || x == VK_LCONTROL.0
                        || x == VK_RCONTROL.0
                        || x == VK_MENU.0
                        || x == VK_LMENU.0
                        || x == VK_RMENU.0
                        || x == VK_LWIN.0
                        || x == VK_RWIN.0
                );
                if !is_mod_only {
                    let dt_ms = take_dt_ms();
                    if let Ok(g) = hook_globals().tx.lock() {
                        if let Some(ref tx) = *g {
                            let _ = tx.send(RawHookEvent::KeyDown {
                                vk,
                                scan: info.scanCode,
                                dt_ms,
                            });
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

fn is_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

pub fn macros_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("SkyEye").join("macros")
}

pub fn sanitize_macro_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(".json");
    if trimmed.is_empty() || trimmed.len() > 48 || trimmed.contains("..") {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Clone)]
pub struct MacroHandle {
    state: Arc<AppState>,
    recording: Arc<AtomicBool>,
    steps: Arc<Mutex<Vec<MacroStep>>>,
    hook_tid: Arc<Mutex<Option<u32>>>,
    worker_join: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
    hook_join: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl MacroHandle {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            recording: Arc::new(AtomicBool::new(false)),
            steps: Arc::new(Mutex::new(Vec::new())),
            hook_tid: Arc::new(Mutex::new(None)),
            worker_join: Arc::new(Mutex::new(None)),
            hook_join: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        if self.is_recording() {
            let _ = self.stop(None, false);
        }
    }

    pub fn start(&self) -> Result<(), String> {
        if self.recording.swap(true, Ordering::SeqCst) {
            return Err("macro recording already active".to_string());
        }
        if let Ok(mut g) = self.steps.lock() {
            g.clear();
        }
        if let Ok(mut lt) = hook_globals().last_ts.lock() {
            *lt = Some(Instant::now());
        }

        let (tx, rx) = mpsc::channel::<RawHookEvent>();
        if let Ok(mut g) = hook_globals().tx.lock() {
            *g = Some(tx);
        }

        self.state.macro_recording.store(true, Ordering::SeqCst);
        self.state.overlay.set_recording_pulse(true);
        self.state.emit_event("macro", json!({ "action": "started" }));

        let st_clone = Arc::clone(&self.state);
        let steps_clone = Arc::clone(&self.steps);
        let worker = thread::Builder::new()
            .name("skyeye-macro-proc".to_string())
            .spawn(move || {
                let mut last_type_at: Option<Instant> = None;
                let my_pid = std::process::id();

                while let Ok(ev) = rx.recv() {
                    match ev {
                        RawHookEvent::MouseClick {
                            button,
                            x,
                            y,
                            dt_ms,
                        } => {
                            let (_hwnd, window, wrect, wpid) = win32::window_at_point(x, y);
                            if wpid == my_pid {
                                continue;
                            }
                            last_type_at = None;
                            let info = st_clone.uia.element_at_point_blocking(x, y);
                            let rel_x = if wrect[2] > 0 {
                                ((x - wrect[0]) as f32 / wrect[2] as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let rel_y = if wrect[3] > 0 {
                                ((y - wrect[1]) as f32 / wrect[3] as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let (uia_name, uia_type) = match info {
                                Some(ref el) if !el.own_window => {
                                    let n = if el.password { String::new() } else { el.name.clone() };
                                    (n, el.control_type.clone())
                                }
                                _ => (String::new(), String::new()),
                            };
                            let step = MacroStep::Click {
                                button: button.to_string(),
                                x,
                                y,
                                window,
                                rel_x,
                                rel_y,
                                uia_name,
                                uia_type,
                                delay_ms: dt_ms,
                            };
                            push_step(&st_clone, &steps_clone, step);
                        }
                        RawHookEvent::KeyDown { vk, scan, dt_ms } => {
                            // Never record keystrokes directed at password input fields
                            if st_clone.uia.is_focus_password_blocking() {
                                last_type_at = None;
                                continue;
                            }
                            let ctrl = is_down(VK_CONTROL.0) || is_down(VK_LCONTROL.0) || is_down(VK_RCONTROL.0);
                            let alt = is_down(VK_MENU.0) || is_down(VK_LMENU.0) || is_down(VK_RMENU.0);
                            let win = is_down(VK_LWIN.0) || is_down(VK_RWIN.0);

                            if ctrl || alt || win {
                                last_type_at = None;
                                if let Some(kname) = win32::vk_to_name(vk) {
                                    let mut keys = Vec::new();
                                    if ctrl {
                                        keys.push("ctrl".to_string());
                                    }
                                    if alt {
                                        keys.push("alt".to_string());
                                    }
                                    if win {
                                        keys.push("win".to_string());
                                    }
                                    keys.push(kname);
                                    push_step(
                                        &st_clone,
                                        &steps_clone,
                                        MacroStep::Hotkey { keys, delay_ms: dt_ms },
                                    );
                                }
                                continue;
                            }

                            if let Some(ch) = win32::vk_to_char(vk, scan) {
                                let now = Instant::now();
                                let coalesce = last_type_at
                                    .map(|t| now.duration_since(t) <= Duration::from_millis(900))
                                    .unwrap_or(false);
                                last_type_at = Some(now);
                                if coalesce {
                                    let mut merged = false;
                                    if let Ok(mut g) = steps_clone.lock() {
                                        if let Some(MacroStep::Type { text, .. }) = g.last_mut() {
                                            text.push_str(&ch);
                                            merged = true;
                                        }
                                    }
                                    if merged {
                                        let cnt = steps_clone.lock().map(|g| g.len()).unwrap_or(0);
                                        st_clone.emit_event(
                                            "macro",
                                            json!({ "action": "step_updated", "step_count": cnt }),
                                        );
                                        continue;
                                    }
                                }
                                push_step(
                                    &st_clone,
                                    &steps_clone,
                                    MacroStep::Type {
                                        text: ch,
                                        delay_ms: dt_ms,
                                    },
                                );
                            } else if let Some(kname) = win32::vk_to_name(vk) {
                                last_type_at = None;
                                push_step(
                                    &st_clone,
                                    &steps_clone,
                                    MacroStep::Hotkey {
                                        keys: vec![kname],
                                        delay_ms: dt_ms,
                                    },
                                );
                            }
                        }
                    }
                }
            })
            .ok();
        if let Ok(mut wj) = self.worker_join.lock() {
            *wj = worker;
        }

        let tid_slot = Arc::clone(&self.hook_tid);
        let hook_th = thread::Builder::new()
            .name("skyeye-macro-hooks".to_string())
            .spawn(move || unsafe {
                let tid = windows::Win32::System::Threading::GetCurrentThreadId();
                if let Ok(mut t) = tid_slot.lock() {
                    *t = Some(tid);
                }
                let hm = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0).ok();
                let hk = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_kbd_proc), None, 0).ok();
                let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
                while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if let Some(h) = hm {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = hk {
                    let _ = UnhookWindowsHookEx(h);
                }
            })
            .ok();
        if let Ok(mut hj) = self.hook_join.lock() {
            *hj = hook_th;
        }

        Ok(())
    }

    pub fn stop(&self, name: Option<String>, save: bool) -> Result<Value, String> {
        self.recording.store(false, Ordering::SeqCst);
        self.state.macro_recording.store(false, Ordering::SeqCst);
        self.state.overlay.set_recording_pulse(false);

        if let Ok(mut tid_g) = self.hook_tid.lock() {
            if let Some(tid) = tid_g.take() {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        }
        if let Ok(mut hj) = self.hook_join.lock() {
            if let Some(j) = hj.take() {
                let _ = j.join();
            }
        }
        if let Ok(mut tx_g) = hook_globals().tx.lock() {
            *tx_g = None;
        }
        if let Ok(mut wj) = self.worker_join.lock() {
            if let Some(j) = wj.take() {
                let _ = j.join();
            }
        }

        let steps = self.steps.lock().map(|g| g.clone()).unwrap_or_default();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let clean_name = name
            .as_deref()
            .and_then(sanitize_macro_name)
            .unwrap_or_else(|| format!("macro_{}", now_ms % 1_000_000));

        let macro_file = MacroFile {
            name: clean_name.clone(),
            version: 1,
            created_ms: now_ms,
            steps,
        };

        let mut saved_path: Option<String> = None;
        if save {
            let p = save_macro(&macro_file)?;
            saved_path = Some(p.to_string_lossy().to_string());
        }

        self.state.emit_event(
            "macro",
            json!({
                "action": "stopped",
                "name": clean_name,
                "saved": save,
                "steps": macro_file.steps.len(),
            }),
        );

        Ok(json!({
            "ok": true,
            "recording": false,
            "name": macro_file.name,
            "saved": save,
            "path": saved_path,
            "macro": macro_file,
        }))
    }

    pub fn list(&self) -> Value {
        let dir = macros_dir();
        let mut items: Vec<MacroSummary> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for ent in entries.flatten() {
                let path = ent.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(meta) = ent.metadata() {
                    if meta.len() > MAX_MACRO_BYTES {
                        continue;
                    }
                }
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    if let Ok(mf) = serde_json::from_str::<MacroFile>(&raw) {
                        items.push(MacroSummary {
                            name: mf.name,
                            steps: mf.steps.len(),
                            created_ms: mf.created_ms,
                        });
                    }
                }
            }
        }
        items.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
        json!({
            "ok": true,
            "recording": self.is_recording(),
            "count": items.len(),
            "macros": items,
        })
    }

    pub fn delete(&self, name: &str) -> Result<Value, String> {
        let Some(clean) = sanitize_macro_name(name) else {
            return Err("invalid macro name".to_string());
        };
        let path = macros_dir().join(format!("{clean}.json"));
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(json!({ "ok": true, "deleted": clean }))
    }

    pub async fn run(&self, name: Option<&str>, inline_steps: Option<Vec<MacroStep>>, speed: f32) -> Value {
        if self.state.paused.load(Ordering::SeqCst) {
            return json!({ "ok": false, "paused": true, "error": "paused" });
        }

        let steps = if let Some(s) = inline_steps {
            s
        } else if let Some(n) = name {
            match load_macro(n) {
                Ok(m) => m.steps,
                Err(e) => return json!({ "ok": false, "error": e }),
            }
        } else {
            return json!({ "ok": false, "error": "macro name or steps required" });
        };

        let spd = speed.clamp(0.5, 5.0);
        let t0 = Instant::now();
        self.state.acting.store(true, Ordering::SeqCst);
        self.state.overlay.set_click_through(true);
        self.state.hud_card.set_click_through(true);
        self.state.overlay.set_mode("acting");

        let mut executed = 0usize;
        let mut results: Vec<Value> = Vec::with_capacity(steps.len());

        for (idx, step) in steps.iter().enumerate() {
            if self.state.paused.load(Ordering::SeqCst) {
                break;
            }
            let delay = match step {
                MacroStep::Click { delay_ms, .. }
                | MacroStep::Type { delay_ms, .. }
                | MacroStep::Hotkey { delay_ms, .. } => *delay_ms,
            };
            let wait_ms = ((delay as f32) / spd).round().clamp(15.0, 3000.0) as u64;
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            if self.state.paused.load(Ordering::SeqCst) {
                break;
            }

            match step {
                MacroStep::Click {
                    button,
                    x,
                    y,
                    window,
                    rel_x,
                    rel_y,
                    uia_name,
                    uia_type,
                    ..
                } => {
                    let mut tx = *x;
                    let mut ty = *y;
                    let mut strategy = "raw_coords";

                    if !uia_name.is_empty() || !uia_type.is_empty() {
                        if let Some(el) = self
                            .state
                            .uia
                            .find_element(0, window.clone(), uia_name.clone(), uia_type.clone())
                            .await
                        {
                            tx = el.x;
                            ty = el.y;
                            strategy = "uia_target";
                        }
                    }
                    if strategy == "raw_coords" && !window.is_empty() {
                        if let Some(w) = win32::find_window_by_title(window) {
                            if let Some((wx, wy, ww, wh)) = win32::window_rect(w.hwnd) {
                                if ww > 0 && wh > 0 {
                                    tx = wx + ((*rel_x) * (ww as f32)).round() as i32;
                                    ty = wy + ((*rel_y) * (wh as f32)).round() as i32;
                                    strategy = "relative_window";
                                }
                            }
                        }
                    }

                    let ok = win32::click_at(tx, ty, button, 1);
                    if ok && self.state.overlay.get_config().click_rings {
                        self.state.annotate.add_click_ring(tx, ty);
                    }
                    executed += 1;
                    results.push(json!({ "index": idx, "op": "click", "ok": ok, "x": tx, "y": ty, "strategy": strategy }));
                }
                MacroStep::Type { text, .. } => {
                    let ok = win32::type_unicode_opts(text, true, None);
                    executed += 1;
                    results.push(json!({ "index": idx, "op": "type", "ok": ok, "chars": text.chars().count() }));
                }
                MacroStep::Hotkey { keys, .. } => {
                    let r = win32::send_hotkey(keys);
                    executed += 1;
                    results.push(json!({ "index": idx, "op": "hotkey", "ok": r.is_ok(), "keys": keys }));
                }
            }
        }

        self.state.acting.store(false, Ordering::SeqCst);
        self.state.overlay.set_click_through(false);
        self.state.hud_card.set_click_through(false);
        if !self.state.paused.load(Ordering::SeqCst) {
            self.state.overlay.set_mode("idle");
        }
        let total_ms = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        self.state.emit_event(
            "macro",
            json!({ "action": "played", "executed": executed, "total_ms": total_ms }),
        );
        json!({
            "ok": true,
            "executed": executed,
            "total_ms": total_ms,
            "results": results,
        })
    }
}

fn push_step(state: &Arc<AppState>, steps: &Arc<Mutex<Vec<MacroStep>>>, step: MacroStep) {
    let step_json = serde_json::to_value(&step).unwrap_or(Value::Null);
    let count = if let Ok(mut g) = steps.lock() {
        if g.len() < MAX_STEPS {
            g.push(step);
        }
        g.len()
    } else {
        0
    };
    state.emit_event(
        "macro",
        json!({ "action": "step", "step_count": count, "step": step_json }),
    );
}

pub fn save_macro(mf: &MacroFile) -> Result<PathBuf, String> {
    let clean = sanitize_macro_name(&mf.name).ok_or_else(|| "invalid macro name".to_string())?;
    let dir = macros_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{clean}.json"));
    let json = serde_json::to_string_pretty(mf).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(path)
}

pub fn load_macro(name_or_path: &str) -> Result<MacroFile, String> {
    let trimmed = name_or_path.trim();
    let path = if trimmed.ends_with(".json") && PathBuf::from(trimmed).exists() {
        PathBuf::from(trimmed)
    } else {
        let clean = sanitize_macro_name(trimmed).ok_or_else(|| "invalid macro name".to_string())?;
        macros_dir().join(format!("{clean}.json"))
    };
    let meta = std::fs::metadata(&path).map_err(|e| format!("macro not found: {e}"))?;
    if meta.len() > MAX_MACRO_BYTES {
        return Err("macro file too large".to_string());
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str::<MacroFile>(&raw).map_err(|e| format!("invalid macro JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_macro_name_blocks_traversal_and_spaces() {
        assert_eq!(sanitize_macro_name("notepad_flow-1"), Some("notepad_flow-1".to_string()));
        assert_eq!(sanitize_macro_name("my_macro.json"), Some("my_macro".to_string()));
        assert_eq!(sanitize_macro_name("../evil"), None);
        assert_eq!(sanitize_macro_name("a..b"), None);
        assert_eq!(sanitize_macro_name("with space"), None);
        assert_eq!(sanitize_macro_name("dir\\name"), None);
        assert_eq!(sanitize_macro_name(""), None);
    }
}
