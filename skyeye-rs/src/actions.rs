use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::confirm;
use crate::journal::JournalEntry;
use crate::ocr;
use crate::overlay::normalize_policy_mode;
use crate::policy::{
    action_target_signature, human_action_summary, is_high_impact_op, is_side_effect_op,
};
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

async fn resolve_target_rect(
    state: &AppState,
    op: &str,
    act: &Value,
    act_win: &str,
    act_hwnd: isize,
) -> (i32, i32, i32, i32) {
    match op {
        "click" | "double_click" | "right_click" | "move" => {
            let x = act.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = act.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            (x - 24, y - 24, 48, 48)
        }
        "click_id" => {
            let elem_ref = act
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| act.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string()))
                .unwrap_or_default();
            if let Some(r) = state.uia.resolve_ref(elem_ref).await {
                return r;
            }
            (state.screen_w / 2 - 40, state.screen_h / 2 - 20, 80, 40)
        }
        "focus_window" | "close_window" => {
            let hwnd = if act_hwnd != 0 {
                act_hwnd
            } else if !act_win.is_empty() {
                win32::find_window_by_title(act_win)
                    .map(|w| w.hwnd)
                    .unwrap_or(0)
            } else {
                0
            };
            if let Some(r) = win32::window_rect(hwnd) {
                return r;
            }
            (state.screen_w / 2 - 120, state.screen_h / 2 - 60, 240, 120)
        }
        _ => (state.screen_w / 2 - 80, state.screen_h / 2 - 30, 160, 60),
    }
}

pub async fn run_actions(
    state: &AppState,
    actions: &[Value],
    default_window: &str,
    default_hwnd: isize,
    policy_override: Option<&str>,
) -> Value {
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

    let policy_mode = policy_override
        .and_then(normalize_policy_mode)
        .map(str::to_string)
        .unwrap_or_else(|| state.get_policy_mode());

    state.acting.store(true, Ordering::SeqCst);
    state.overlay.set_click_through(true);
    state.hud_card.set_click_through(true);
    state.overlay.set_mode("acting");
    state.overlay.trigger_flash();
    let t_batch = Instant::now();
    let mut executed = 0usize;
    let mut results: Vec<Value> = Vec::with_capacity(actions.len());
    let mut loop_guard_triggered = false;
    let mut step_failed = false;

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

        let target_sig = action_target_signature(&op, act, act_win, act_hwnd);
        let summary = human_action_summary(&op, act, act_win);

        // 1. Loop Guard (3 consecutive identical side-effect ops within 10s with 0 frame delta)
        if policy_mode != "guide" && is_side_effect_op(&op) {
            let tripped = state
                .loop_guard
                .lock()
                .map(|mut lg| lg.check_and_record(&op, &target_sig))
                .unwrap_or(false);
            if tripped {
                loop_guard_triggered = true;
                let ms = (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
                state.journal.append(JournalEntry {
                    ts: String::new(),
                    op: op.clone(),
                    target: target_sig,
                    policy_mode: policy_mode.clone(),
                    latency_ms: ms,
                    ok: false,
                    summary: format!("loop_guard_triggered: {summary}"),
                });
                results.push(json!({
                    "index": idx,
                    "op": op,
                    "ok": false,
                    "error": "loop_guard_triggered",
                    "ms": ms,
                }));
                break;
            }
        }

        // 2. Guide / Dry-Run Policy: validate & highlight targets via /annotate without injecting input
        if policy_mode == "guide" && is_side_effect_op(&op) {
            let (rx, ry, rw, rh) =
                resolve_target_rect(state, &op, act, act_win, act_hwnd).await;
            state
                .annotate
                .add_box([rx, ry, rw, rh], format!("GUIDE: {summary}"), "#22D3EE", 2200);
            let ms = (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
            state.journal.append(JournalEntry {
                ts: String::new(),
                op: op.clone(),
                target: target_sig,
                policy_mode: policy_mode.clone(),
                latency_ms: ms,
                ok: true,
                summary: format!("guide: {summary}"),
            });
            results.push(json!({
                "index": idx,
                "op": op,
                "ok": true,
                "dry_run": true,
                "policy_mode": "guide",
                "target": [rx, ry, rw, rh],
                "ms": ms,
            }));
            executed += 1;
            continue;
        }

        // 3. Confirm Policy (completely bypassed when never_ask_approval is true)
        let never_ask = state.never_ask_approval.load(Ordering::SeqCst);
        let needs_confirm = !never_ask
            && is_side_effect_op(&op)
            && (policy_mode == "confirm"
                || (state.confirm_high_impact.load(Ordering::SeqCst)
                    && is_high_impact_op(&op, act)));
        if needs_confirm {
            let (rx, ry, rw, rh) =
                resolve_target_rect(state, &op, act, act_win, act_hwnd).await;
            let anchor_x = rx + rw / 2;
            let anchor_y = ry + rh / 2;
            let summary_c = summary.clone();
            let approved = tokio::task::spawn_blocking(move || {
                confirm::prompt_confirm(&summary_c, anchor_x, anchor_y, 10_000)
            })
            .await
            .unwrap_or(false);

            if !approved {
                let ms = (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
                state.journal.append(JournalEntry {
                    ts: String::new(),
                    op: op.clone(),
                    target: target_sig,
                    policy_mode: policy_mode.clone(),
                    latency_ms: ms,
                    ok: false,
                    summary: format!("denied: {summary}"),
                });
                results.push(json!({
                    "index": idx,
                    "op": op,
                    "ok": false,
                    "error": "confirmation_denied",
                    "ms": ms,
                }));
                break;
            }
        }

        let click_rings_on = state.overlay.get_config().click_rings;
        step_failed = false;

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
                        if state.paused.load(Ordering::SeqCst) {
                            break;
                        }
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
                    step_failed = true;
                    json!({
                        "index": idx,
                        "op": op,
                        "ok": false,
                        "error": format!("window not found: {act_win}"),
                    })
                } else {
                    json!({ "index": idx, "op": op, "ok": ok, "hwnd": target_hwnd, "title": matched_title })
                }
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
                if ok && click_rings_on {
                    state.annotate.add_click_ring(x, y);
                }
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
                        step_failed = true;
                        json!({ "index": idx, "op": op, "ok": false, "error": e })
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
                    if click_rings_on {
                        if let (Some(cx), Some(cy)) = (
                            res.get("x").and_then(|v| v.as_i64()),
                            res.get("y").and_then(|v| v.as_i64()),
                        ) {
                            if cx != 0 || cy != 0 {
                                state.annotate.add_click_ring(cx as i32, cy as i32);
                            }
                        }
                    }
                    let mut out = res;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("index".to_string(), json!(idx));
                        obj.insert("op".to_string(), json!(op));
                    }
                    out
                } else {
                    step_failed = true;
                    let err = res
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("stale_element");
                    json!({ "index": idx, "op": op, "ok": false, "error": err })
                }
            }
            "wait_for_window" => {
                let title_q = act
                    .get("title")
                    .or_else(|| act.get("window"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(act_win);
                let timeout_ms = act
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    .clamp(50, 30_000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut matched = None;
                while Instant::now() <= deadline {
                    if state.paused.load(Ordering::SeqCst) {
                        break;
                    }
                    if !title_q.is_empty() {
                        if let Some(w) = win32::find_window_by_title(title_q) {
                            matched = Some(w);
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if let Some(w) = matched {
                    json!({ "index": idx, "op": op, "ok": true, "hwnd": w.hwnd, "pid": w.pid, "title": w.title })
                } else {
                    step_failed = true;
                    json!({ "index": idx, "op": op, "ok": false, "error": "wait_timeout", "title": title_q })
                }
            }
            "wait_for_ui" => {
                let name_q = act
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ct_q = act
                    .get("control_type")
                    .or_else(|| act.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let win_q = act_win.to_string();
                let timeout_ms = act
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    .clamp(50, 30_000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut matched = None;
                while Instant::now() <= deadline {
                    if state.paused.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Some(el) = state
                        .uia
                        .find_element(act_hwnd, win_q.clone(), name_q.clone(), ct_q.clone())
                        .await
                    {
                        matched = Some(el);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                if let Some(el) = matched {
                    json!({
                        "index": idx,
                        "op": op,
                        "ok": true,
                        "name": el.name,
                        "control_type": el.control_type,
                        "window": el.window,
                        "rect": el.rect,
                        "x": el.x,
                        "y": el.y,
                    })
                } else {
                    step_failed = true;
                    json!({ "index": idx, "op": op, "ok": false, "error": "wait_timeout", "name": name_q })
                }
            }
            "wait_for_ocr" => {
                let text_q = act
                    .get("text")
                    .or_else(|| act.get("query"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let win_q = act_win.to_string();
                let timeout_ms = act
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    .clamp(50, 30_000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut matched: Option<Value> = None;
                while Instant::now() <= deadline {
                    if state.paused.load(Ordering::SeqCst) || text_q.is_empty() {
                        break;
                    }
                    let wq = win_q.clone();
                    let tq = text_q.clone();
                    if let Ok(res) = tokio::task::spawn_blocking(move || ocr::run_ocr(&wq, &tq)).await {
                        if let Some(arr) = res.get("matches").and_then(|v| v.as_array()) {
                            if let Some(first) = arr.first() {
                                matched = Some(first.clone());
                                break;
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(140)).await;
                }
                if let Some(m) = matched {
                    let rx = m.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let ry = m.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let rw = m.get("w").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let rh = m.get("h").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let cx = m.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let cy = m.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let mt = m.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    json!({
                        "index": idx,
                        "op": op,
                        "ok": true,
                        "matched_text": mt,
                        "rect": [rx, ry, rw, rh],
                        "x": cx,
                        "y": cy,
                    })
                } else {
                    step_failed = true;
                    json!({ "index": idx, "op": op, "ok": false, "error": "wait_timeout", "text": text_q })
                }
            }
            _ => {
                step_failed = true;
                json!({ "index": idx, "op": op, "ok": false, "error": format!("unsupported op: {op}") })
            }
        };

        let ms = (t_step.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
        let step_ok = step_res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if let Some(obj) = step_res.as_object_mut() {
            obj.insert("ms".to_string(), json!(ms));
        }
        state.journal.append(JournalEntry {
            ts: String::new(),
            op: op.clone(),
            target: target_sig,
            policy_mode: policy_mode.clone(),
            latency_ms: ms,
            ok: step_ok,
            summary,
        });
        results.push(step_res);
        if step_failed {
            break;
        }
        executed += 1;
    }

    state.acting.store(false, Ordering::SeqCst);
    state.overlay.set_click_through(false);
    state.hud_card.set_click_through(false);
    if !state.paused.load(Ordering::SeqCst) {
        state.overlay.set_mode("idle");
    }
        let total_ms = (t_batch.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
    state.emit_event(
        "act",
        json!({
            "ok": !loop_guard_triggered && !step_failed,
            "executed": executed,
            "total_ms": total_ms,
            "policy_mode": policy_mode,
            "window": default_window,
            "loop_guard_triggered": loop_guard_triggered,
        }),
    );
    if loop_guard_triggered {
        return json!({
            "ok": false,
            "loop_guard_triggered": true,
            "error": "loop_guard_triggered",
            "executed": executed,
            "results": results,
            "total_ms": total_ms,
        });
    }
    json!({
        "ok": true,
        "executed": executed,
        "results": results,
        "total_ms": total_ms,
    })
}
