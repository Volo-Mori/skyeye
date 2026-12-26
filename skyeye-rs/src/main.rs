mod actions;
mod annotate;
mod capture;
mod cli;
mod confirm;
mod esc;
mod hud_card;
mod journal;
mod mcp;
mod ocr;
mod overlay;
mod policy;
mod state;
mod tray;
mod uia;
mod win32;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rand::RngCore;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::annotate::AnnotateHandle;
use crate::hud_card::{HudCardHandle, HudRequest};
use crate::journal::JournalHandle;
use crate::overlay::{
    FPS_OPTIONS, OverlayHandle, OverlayPatch, POLICY_MODES, POSITIONS, REACTIVE_PRESETS, STYLES,
    THEMES,
};
use crate::state::AppState;
use crate::tray::TrayHandle;
use crate::uia::UiaHandle;

const DEFAULT_PORT: u16 = 17777;
const STUDIO_HTML: &str = include_str!("studio.html");

fn init_auth_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut token = String::with_capacity(64);
    for b in bytes {
        token.push_str(&format!("{b:02x}"));
    }

    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("SkyEye");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("token"), &token);
    token
}

fn json_resp(code: StatusCode, body: Value) -> Response {
    (code, Json(body)).into_response()
}

/// Drain a small request body before returning an early 401/403 so Windows TCP
/// does not send a RST (WinError 10053) while the client reads the HTTP error.
async fn reject_with_drain(req: Request, code: StatusCode, msg: &str) -> Response {
    let _ = axum::body::to_bytes(req.into_body(), 64 * 1024).await;
    let mut resp = json_resp(code, json!({ "ok": false, "error": msg }));
    resp.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    resp
}

/// Hardened middleware: loopback Host allowlist, strict CSRF guard, Bearer auth.
/// Browser `Origin: http://127.0.0.1:<port>` is permitted ONLY on `/overlay` and `/overlay/preview`
/// (with valid Bearer auth). All other endpoints reject ANY Origin / Sec-Fetch-Site header.
async fn security_guard(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let path = req.uri().path();

    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = host_raw.split(':').next().unwrap_or("").to_ascii_lowercase();
    if host != "127.0.0.1" && host != "localhost" && !host.is_empty() {
        return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden host").await;
    }

    let is_studio_page = path == "/studio" && req.method() == axum::http::Method::GET;
    let is_studio_api = path == "/overlay"
        || path == "/overlay/preview"
        || path == "/hud"
        || (path == "/journal" && req.method() == axum::http::Method::GET);
    let expected_origin = format!("http://127.0.0.1:{}", state.port);

    if is_studio_page {
        if headers.contains_key(header::ORIGIN) {
            return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden origin").await;
        }
        if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if sfs != "none" && sfs != "same-origin" {
                return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden fetch site").await;
            }
        }
        return next.run(req).await;
    }

    if is_studio_api {
        if let Some(orig) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if orig != expected_origin {
                return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden origin").await;
            }
        }
        if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if sfs != "same-origin" {
                return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden fetch site").await;
            }
        }
    } else if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden host").await;
    }

    if path != "/status" {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let Some(token) = auth.strip_prefix("Bearer ").map(str::trim) else {
            return reject_with_drain(req, StatusCode::UNAUTHORIZED, "unauthorized").await;
        };
        let eq: bool = token.as_bytes().ct_eq(state.auth_token.as_bytes()).into();
        if !eq {
            return reject_with_drain(req, StatusCode::UNAUTHORIZED, "unauthorized").await;
        }
    }

    next.run(req).await
}

async fn handle_status(State(state): State<Arc<AppState>>) -> Response {
    json_resp(StatusCode::OK, state.status_json())
}

async fn handle_windows() -> Response {
    let windows = tokio::task::spawn_blocking(win32::list_windows)
        .await
        .unwrap_or_default();
    let count = windows.len();
    json_resp(
        StatusCode::OK,
        json!({ "ok": true, "count": count, "windows": windows }),
    )
}

async fn handle_ui(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let max_items = q
        .get("max")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(120);
    let as_text = q
        .get("format")
        .map(|s| s.eq_ignore_ascii_case("text"))
        .unwrap_or(true);
    let diff_only = q
        .get("diff")
        .map(|s| matches!(s.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let hwnd = q
        .get("hwnd")
        .and_then(|v| v.parse::<isize>().ok())
        .unwrap_or(0);
    let window = q.get("window").cloned().unwrap_or_default();

    let res = state
        .uia
        .tree(max_items, hwnd, window, as_text, diff_only)
        .await;
    json_resp(StatusCode::OK, res)
}

async fn handle_frame(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let maxw = q
        .get("maxw")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1280);
    let quality = q
        .get("q")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(80);
    let hwnd = q
        .get("hwnd")
        .and_then(|v| v.parse::<isize>().ok())
        .unwrap_or(0);
    let window = q.get("window").cloned().unwrap_or_default();
    let name = if q.get("grid").map(|s| s == "1").unwrap_or(false) {
        "grid.jpg"
    } else {
        "latest.jpg"
    };

    let s = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        let mut target_hwnd = hwnd;
        if target_hwnd == 0 && !window.is_empty() {
            if let Some(w) = win32::find_window_by_title(&window) {
                target_hwnd = w.hwnd;
            }
        }
        let frame = capture::capture_bgra(target_hwnd)?;
        let thumb = capture::luma_thumb(&frame, 8);
        let pct = {
            let mut guard = s.last_thumb.lock().unwrap();
            let p = guard
                .as_ref()
                .map(|prev| capture::diff_pct(prev, &thumb))
                .unwrap_or(0.0);
            *guard = Some(thumb);
            p
        };
        if let Ok(mut d) = s.last_diff_pct.lock() {
            *d = pct;
        }
        if pct >= 0.25 {
            if let Ok(mut ts) = s.last_change_ts.lock() {
                *ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs_f64());
            }
        }
        let seq = s.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let path = capture::save_jpeg(&frame, maxw, quality, name)?;
        Ok::<Value, String>(json!({
            "ok": true,
            "path": path.to_string_lossy(),
            "width": frame.width,
            "height": frame.height,
            "frame_seq": seq,
            "diff_pct": pct,
        }))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    match res {
        Ok(val) => json_resp(StatusCode::OK, val),
        Err(err) => json_resp(StatusCode::INTERNAL_SERVER_ERROR, json!({ "ok": false, "error": err })),
    }
}

async fn handle_ocr(Query(q): Query<HashMap<String, String>>) -> Response {
    let window = q.get("window").cloned().unwrap_or_default();
    let query = q.get("query").cloned().unwrap_or_default();
    let res = tokio::task::spawn_blocking(move || ocr::run_ocr(&window, &query))
        .await
        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
    json_resp(StatusCode::OK, res)
}

async fn handle_launch(Json(body): Json<Value>) -> Response {
    let app = body
        .get("path")
        .or_else(|| body.get("app"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let args: Vec<String> = body
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let res = actions::launch_app(&app, &args);
    json_resp(StatusCode::OK, res)
}

async fn handle_wait_change(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let timeout_s = body
        .get("timeout_s")
        .and_then(|v| v.as_f64())
        .unwrap_or(3.0)
        .clamp(0.1, 30.0);
    let min_pct = body
        .get("min_pct")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.25);

    let baseline = tokio::task::spawn_blocking(|| {
        capture::capture_bgra(0).map(|f| capture::luma_thumb(&f, 8))
    })
    .await
    .ok()
    .and_then(|r| r.ok());

    let Some(base) = baseline else {
        return json_resp(
            StatusCode::OK,
            json!({ "ok": false, "error": "capture failed" }),
        );
    };

    let t0 = Instant::now();
    let deadline = t0 + Duration::from_secs_f64(timeout_s);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let cur = tokio::task::spawn_blocking(|| {
            capture::capture_bgra(0).map(|f| capture::luma_thumb(&f, 8))
        })
        .await
        .ok()
        .and_then(|r| r.ok());
        if let Some(c) = cur {
            let pct = capture::diff_pct(&base, &c);
            if pct >= min_pct {
                if let Ok(mut d) = state.last_diff_pct.lock() {
                    *d = pct;
                }
                return json_resp(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "changed": true,
                        "diff_pct": pct,
                        "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
                    }),
                );
            }
        }
    }

    json_resp(
        StatusCode::OK,
        json!({
            "ok": true,
            "changed": false,
            "diff_pct": 0.0,
            "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
        }),
    )
}

async fn handle_act(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let actions = body
        .get("actions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let default_window = body.get("window").and_then(|v| v.as_str()).unwrap_or("");
    let default_hwnd = body
        .get("hwnd")
        .and_then(|v| v.as_i64())
        .map(|v| v as isize)
        .unwrap_or(0);
    let policy_override = body.get("policy_mode").and_then(|v| v.as_str());
    let res =
        actions::run_actions(&state, &actions, default_window, default_hwnd, policy_override).await;
    json_resp(StatusCode::OK, res)
}

async fn handle_annotate(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let x = body.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let y = body.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let w = body.get("w").and_then(|v| v.as_i64()).unwrap_or(100) as i32;
    let h = body.get("h").and_then(|v| v.as_i64()).unwrap_or(40) as i32;
    let label = body
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let color = body
        .get("color")
        .and_then(|v| v.as_str())
        .unwrap_or("#22D3EE");
    let duration_ms = body
        .get("duration_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(2000);
    let (id, dur) = state
        .annotate
        .add_box([x, y, w, h], label, color, duration_ms);
    json_resp(
        StatusCode::OK,
        json!({ "ok": true, "id": id, "duration_ms": dur }),
    )
}

async fn handle_journal(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50);
    let entries = state.journal.read_recent(limit);
    json_resp(
        StatusCode::OK,
        json!({ "ok": true, "count": entries.len(), "entries": entries }),
    )
}

async fn handle_say(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let st = body.get("state").and_then(|v| v.as_str()).unwrap_or("speaking");
    state.overlay.set_mode(st);
    json_resp(StatusCode::OK, json!({ "ok": true }))
}

async fn handle_studio() -> Response {
    let mut resp = (StatusCode::OK, STUDIO_HTML).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'self' 'unsafe-inline'; connect-src 'self'"),
    );
    resp
}

async fn handle_get_hud(State(state): State<Arc<AppState>>) -> Response {
    let entries = state.hud_card.history();
    json_resp(
        StatusCode::OK,
        json!({ "ok": true, "count": entries.len(), "cards": entries }),
    )
}

async fn handle_post_hud(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let req: HudRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => {
            return json_resp(
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "error": format!("invalid /hud payload: {e}") }),
            );
        }
    };
    match state.hud_card.apply(req) {
        Ok(card) => json_resp(StatusCode::OK, json!({ "ok": true, "card": card })),
        Err(err) => json_resp(StatusCode::BAD_REQUEST, json!({ "ok": false, "error": err })),
    }
}

async fn handle_get_overlay(State(state): State<Arc<AppState>>) -> Response {
    let cfg = state.overlay.get_config();
    json_resp(
        StatusCode::OK,
        json!({
            "ok": true,
            "config": cfg,
            "styles": STYLES,
            "themes": THEMES,
            "reactive_presets": REACTIVE_PRESETS,
            "policy_modes": POLICY_MODES,
            "positions": POSITIONS,
            "fps_options": FPS_OPTIONS,
            "scale_range": [0.6, 1.5],
            "opacity_range": [0.2, 1.0],
            "idle_dim_range": [0.1, 1.0],
            "speed_range": [0.2, 3.0],
            "glow_range": [0.0, 2.0],
            "margin_range": [0, 200],
        }),
    )
}

async fn handle_post_overlay(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let patch: OverlayPatch = match serde_json::from_value(body) {
        Ok(p) => p,
        Err(e) => {
            return json_resp(
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "error": format!("invalid overlay payload: {e}") }),
            );
        }
    };
    match state.overlay.update_config(patch) {
        Ok(cfg) => {
            state.sync_overlay_policy();
            json_resp(StatusCode::OK, json!({ "ok": true, "config": cfg }))
        }
        Err(err) => json_resp(StatusCode::BAD_REQUEST, json!({ "ok": false, "error": err })),
    }
}

async fn handle_overlay_preview(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let mode = body
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("acting");
    let duration_ms = body
        .get("duration_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(2000);
    match state.overlay.preview_state(mode, duration_ms) {
        Ok(()) => json_resp(
            StatusCode::OK,
            json!({ "ok": true, "state": mode, "duration_ms": duration_ms.clamp(200, 10_000) }),
        ),
        Err(err) => json_resp(StatusCode::BAD_REQUEST, json!({ "ok": false, "error": err })),
    }
}

async fn handle_pause(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("manual")
        .to_string();
    state.set_paused(reason);
    json_resp(StatusCode::OK, json!({ "ok": true, "paused": true }))
}

async fn handle_resume(State(state): State<Arc<AppState>>) -> Response {
    state.resume();
    json_resp(StatusCode::OK, json!({ "ok": true, "paused": false }))
}

async fn handle_stop(State(state): State<Arc<AppState>>) -> Response {
    let s = Arc::clone(&state);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        s.shutdown.notify_waiters();
    });
    let mut resp = json_resp(StatusCode::OK, json!({ "ok": true, "stopping": true }));
    resp.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    resp
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(sub) = args.get(1).map(|s| s.as_str()) {
        match sub {
            "doctor" => {
                let as_json = args.iter().any(|a| a == "--json");
                std::process::exit(cli::run_doctor(as_json));
            }
            "mcp" => {
                std::process::exit(mcp::run_mcp_stdio());
            }
            "connect" => {
                let target = args.get(2).map(|s| s.as_str()).unwrap_or("");
                let dry_run = args.iter().any(|a| a == "--dry-run");
                std::process::exit(cli::run_connect(target, dry_run));
            }
            _ => {}
        }
    }

    let mut port = DEFAULT_PORT;
    let mut no_overlay = false;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            if let Ok(p) = args[i + 1].parse::<u16>() {
                port = p;
            }
            i += 1;
        } else if args[i] == "--no-overlay" {
            no_overlay = true;
        }
        i += 1;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    rt.block_on(run_daemon(port, no_overlay));
}

async fn run_daemon(port: u16, no_overlay: bool) {
    // Bind TCP socket & write bearer token immediately before spawning COM/overlay/esc threads
    let token = init_auth_token();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind 127.0.0.1");

    win32::init_dpi_and_elevation();
    let (screen_w, screen_h) = win32::screen_size();
    let uia = UiaHandle::spawn();
    let overlay = if no_overlay {
        OverlayHandle::disabled()
    } else {
        OverlayHandle::spawn()
    };
    let annotate = if no_overlay {
        AnnotateHandle::disabled()
    } else {
        AnnotateHandle::spawn()
    };
    let hud_card = if no_overlay {
        HudCardHandle::disabled()
    } else {
        HudCardHandle::spawn(overlay.clone())
    };
    let journal = JournalHandle::new();
    let mut state_inner = AppState::new(
        port,
        token,
        (screen_w, screen_h),
        uia,
        (overlay.clone(), annotate.clone(), hud_card.clone()),
        journal,
    );
    state_inner.dragging_orb = overlay.dragging_flag();
    let state = Arc::new(state_inner);

    let tray = if no_overlay {
        TrayHandle::disabled()
    } else {
        TrayHandle::spawn(Arc::clone(&state))
    };

    let esc_running = Arc::new(AtomicBool::new(true));
    esc::spawn_esc_listener(Arc::clone(&state), Arc::clone(&esc_running));

    let app = Router::new()
        .route("/status", get(handle_status))
        .route("/studio", get(handle_studio))
        .route("/windows", get(handle_windows))
        .route("/ui", get(handle_ui))
        .route("/frame", get(handle_frame))
        .route("/ocr", get(handle_ocr))
        .route("/launch", post(handle_launch))
        .route("/wait_change", post(handle_wait_change))
        .route("/act", post(handle_act))
        .route(
            "/annotate",
            post(handle_annotate).route_layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/journal",
            get(handle_journal).route_layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/hud",
            get(handle_get_hud)
                .post(handle_post_hud)
                .route_layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route("/say", post(handle_say))
        .route(
            "/overlay",
            get(handle_get_overlay)
                .post(handle_post_overlay)
                .route_layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/overlay/preview",
            post(handle_overlay_preview).route_layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/pause", post(handle_pause))
        .route("/resume", post(handle_resume))
        .route("/stop", post(handle_stop))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            security_guard,
        ))
        .with_state(Arc::clone(&state));

    println!(
        "SkyEye Rust v2.4.0 listening on http://{addr} (overlay={}, studio=/studio, auth=bearer, uia=CUIAutomation8)",
        if no_overlay { "off" } else { "on" }
    );

    let s = Arc::clone(&state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = s.shutdown.notified() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        })
        .await
        .expect("axum server error");

    esc_running.store(false, Ordering::Relaxed);
    tray.stop();
    hud_card.stop();
    annotate.stop();
    overlay.stop();
}
