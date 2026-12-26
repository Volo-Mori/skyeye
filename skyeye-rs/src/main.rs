mod actions;
mod state;
mod uia;
mod win32;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rand::RngCore;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::state::AppState;
use crate::uia::UiaHandle;

const DEFAULT_PORT: u16 = 17777;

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

/// Hardened middleware: loopback Host allowlist, Origin/Sec-Fetch-Site CSRF guard, Bearer auth.
async fn security_guard(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();

    // 1. Loopback Host allowlist
    let host_raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = host_raw.split(':').next().unwrap_or("").to_ascii_lowercase();
    if host != "127.0.0.1" && host != "localhost" && !host.is_empty() {
        return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden host").await;
    }

    // 2. CSRF shield: block any cross-origin browser fetch()/form POST
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return reject_with_drain(req, StatusCode::FORBIDDEN, "forbidden host").await;
    }

    // 3. Bearer auth (constant-time compare) on every route except /status
    if req.uri().path() != "/status" {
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
    let hwnd = q
        .get("hwnd")
        .and_then(|v| v.parse::<isize>().ok())
        .unwrap_or(0);
    let window = q.get("window").cloned().unwrap_or_default();

    let res = state.uia.tree(max_items, hwnd, window, as_text).await;
    json_resp(StatusCode::OK, res)
}

async fn handle_act(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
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
    let res = actions::run_actions(&state, &actions, default_window, default_hwnd).await;
    json_resp(StatusCode::OK, res)
}

async fn handle_say(Json(_body): Json<Value>) -> Response {
    json_resp(StatusCode::OK, json!({ "ok": true }))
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

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut port = DEFAULT_PORT;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            if let Ok(p) = args[i + 1].parse::<u16>() {
                port = p;
            }
            i += 1;
        }
        i += 1;
    }

    win32::init_dpi_and_elevation();
    let (screen_w, screen_h) = win32::screen_size();
    let token = init_auth_token();
    let uia = UiaHandle::spawn();
    let state = Arc::new(AppState::new(token, screen_w, screen_h, uia));

    let app = Router::new()
        .route("/status", get(handle_status))
        .route("/windows", get(handle_windows))
        .route("/ui", get(handle_ui))
        .route("/act", post(handle_act))
        .route("/say", post(handle_say))
        .route("/pause", post(handle_pause))
        .route("/resume", post(handle_resume))
        .route("/stop", post(handle_stop))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            security_guard,
        ))
        .with_state(Arc::clone(&state));

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind 127.0.0.1");
    println!("SkyEye Rust v2 listening on http://{addr} (auth=bearer, uia=CUIAutomation8)");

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
}
