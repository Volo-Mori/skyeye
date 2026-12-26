use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::state::AppState;
use crate::win32;

pub fn resolve_app_alias(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "chrome" => r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
        "brave" => {
            if let Some(la) = std::env::var_os("LOCALAPPDATA") {
                format!(
                    "{}\\BraveSoftware\\Brave-Browser\\Application\\brave.exe",
                    la.to_string_lossy()
                )
            } else {
                name.to_string()
            }
        }
        "notepad" => "notepad.exe".to_string(),
        "calc" | "calculator" => "calc.exe".to_string(),
        "explorer" => "explorer.exe".to_string(),
        "cmd" => "cmd.exe".to_string(),
        "powershell" | "ps" => "powershell.exe".to_string(),
        "wt" | "terminal" => "wt.exe".to_string(),
        _ => name.to_string(),
    }
}

pub fn launch_app(app: &str, args: &[String]) -> Value {
    if app.trim().is_empty() {
        return json!({ "ok": false, "error": "empty app path" });
    }
    let resolved = resolve_app_alias(app);
    match Command::new(&resolved).args(args).spawn() {
        Ok(child) => json!({ "ok": true, "pid": child.id(), "app": resolved }),
        Err(e) => json!({ "ok": false, "error": format!("launch failed: {e}"), "app": resolved }),
    }
}

pub async fn run_actions(state: &AppState, actions: &[Value], default_window: &str, default_hwnd: isize) -> Value {
    if state.paused.load(Ordering::SeqCst) {
        let reason = state
            .pause_reason
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        return json!({
            "ok": false,
            "paused": true,
            "reason": reason,
            "executed": 0,
        });
    }

    state.acting.store(true, Ordering::SeqCst);
    state.overlay.set_mode("acting");
    state.overlay.trigger_flash();
    let t_batch = Instant::now();
    let mut executed = 0usize;
    let mut results: Vec<Value> = Vec::with_capacity(actions.len());

    for (idx, act) in actions.iter().enumerate() {
        if state.paused.load(Ordering::SeqCst) {
            let reason = state
                .pause_reason
                .lock()
                .map(|s| s.clone())
                .unwrap_or_default();
            results.push(json!({ "index": idx, "aborted": true, "reason": reason }));
            break;
        }

        let t_step = Instant::now();
        let op = act
            .get("op")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let act_win = act
            .get("window")
            .and_then(|v| v.as_str())
            .unwrap_or(default_window);
        let act_hwnd = act
            .get("hwnd")
            .and_then(|v| v.as_i64())
            .map(|v| v as isize)
            .unwrap_or(default_hwnd);

        let mut step_res = match op.as_str() {
            "launch" => {
                let app = act
                    .get("path")
                    .or_else(|| act.get("app"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let args: Vec<String> = act
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut r = launch_app(app, &args);
                if let Some(obj) = r.as_object_mut() {
                    obj.insert("index".to_string(), json!(idx));
                    obj.insert("op".to_string(), json!(op));
                }
                r
            }
            "sleep" => {
                let ms = act.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
                if ms > 0 {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                json!({ "index": idx, "op": op, "ok": true, "ms_slept": ms })
            }
            "say" => {
                let text = act.get("text").and_then(|v| v.as_str()).unwrap_or("");
                json!({ "index": idx, "op": op, "ok": true, "text": text })
            }
            "wait_settle" => {
                let quiet_ms = act.get("quiet_ms").and_then(|v| v.as_u64()).unwrap_or(60);
                let timeout_ms = act.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(600);
                let wait_ms = quiet_ms.min(timeout_ms);
                if wait_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                }
                let elapsed = t_step.elapsed().as_secs_f64() * 1000.0;
                json!({
                    "index": idx,
                    "op": op,
                    "ok": true,
                    "settled": true,
                    "elapsed_ms": (elapsed * 100.0).round() / 100.0,
                })
            }
            "focus_window" | "close_window" => {
                let mut target_hwnd = act_hwnd;
                let mut matched_title = String::new();
                let timeout_ms = act.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(1500);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);

                let ok = if op == "focus_window" {
                    let mut focused = false;
                    loop {
                        if target_hwnd == 0 && !act_win.is_empty() {
                            if let Some(w) = win32::find_window_by_title(act_win) {
                                target_hwnd = w.hwnd;
                                matched_title = w.title;
                            }
                        }
                        if target_hwnd != 0 && win32::focus_hwnd(target_hwnd) {
                            focused = true;
                            break;
                        }
                        if Instant::now() >= deadline {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    focused
                } else {
                    if target_hwnd == 0 && !act_win.is_empty() {
                        if let Some(w) = win32::find_window_by_title(act_win) {
                            target_hwnd = w.hwnd;
                            matched_title = w.title;
                        }
                    }
                    target_hwnd != 0 && win32::close_hwnd(target_hwnd)
                };

                if target_hwnd == 0 {
                    results.push(json!({
                        "index": idx,
                        "op": op,
                        "ok": false,
                        "error": format!("window not found: {act_win}"),
                        "ms": (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0,
                    }));
                    break;
                }
                json!({ "index": idx, "op": op, "ok": ok, "hwnd": target_hwnd, "title": matched_title })
            }
            "click" | "double_click" | "right_click" => {
                let x = act.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = act.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let button = match op.as_str() {
                    "right_click" => "right",
                    _ => act.get("button").and_then(|v| v.as_str()).unwrap_or("left"),
                };
                let count = if op == "double_click" { 2 } else { 1 };
                let ok = win32::click_at(x, y, button, count);
                json!({ "index": idx, "op": op, "ok": ok, "x": x, "y": y })
            }
            "move" => {
                let x = act.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let y = act.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let ok = win32::move_mouse(x, y);
                json!({ "index": idx, "op": op, "ok": ok, "x": x, "y": y })
            }
            "type" => {
                let text = act.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let fast = act.get("fast").and_then(|v| v.as_bool()).unwrap_or(false);
                let chunk_size = act
                    .get("chunk_size")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize);
                let ok = win32::type_unicode_opts(text, fast, chunk_size);
                json!({ "index": idx, "op": op, "ok": ok, "chars": text.chars().count(), "fast": fast })
            }
            "hotkey" => {
                let (keys, combo_str): (Vec<String>, String) =
                    if let Some(arr) = act.get("keys").and_then(|v| v.as_array()) {
                        let v: Vec<String> = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect();
                        let s = v.join("+");
                        (v, s)
                    } else if let Some(combo) = act.get("combo").and_then(|v| v.as_str()) {
                        let v: Vec<String> = combo
                            .split('+')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        (v, combo.to_string())
                    } else {
                        (Vec::new(), String::new())
                    };
                match win32::send_hotkey(&keys) {
                    Ok(()) => json!({ "index": idx, "op": op, "ok": true, "keys": combo_str }),
                    Err(e) => {
                        results.push(json!({
                            "index": idx,
                            "op": op,
                            "ok": false,
                            "error": e,
                            "ms": (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0,
                        }));
                        break;
                    }
                }
            }
            "click_id" => {
                let elem_ref = act
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| act.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string()))
                    .unwrap_or_default();
                let res = state.uia.invoke_ref(elem_ref).await;
                if res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let mut out = res;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("index".to_string(), json!(idx));
                        obj.insert("op".to_string(), json!(op));
                    }
                    out
                } else {
                    let err = res
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("stale_element");
                    results.push(json!({
                        "index": idx,
                        "op": op,
                        "ok": false,
                        "error": err,
                        "ms": (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0,
                    }));
                    break;
                }
            }
            _ => {
                results.push(json!({
                    "index": idx,
                    "op": op,
                    "ok": false,
                    "error": format!("unsupported op: {op}"),
                    "ms": (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0,
                }));
                break;
            }
        };

        let ms = (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
        if let Some(obj) = step_res.as_object_mut() {
            obj.insert("ms".to_string(), json!(ms));
        }
        results.push(step_res);
        executed += 1;
    }

    state.acting.store(false, Ordering::SeqCst);
    if !state.paused.load(Ordering::SeqCst) {
        state.overlay.set_mode("idle");
    }
    let total_ms = (t_batch.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
    json!({
        "ok": true,
        "executed": executed,
        "results": results,
        "total_ms": total_ms,
    })
}
