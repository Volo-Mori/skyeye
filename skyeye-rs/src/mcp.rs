use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const DAEMON_ADDR: &str = "127.0.0.1:17777";

fn load_token() -> String {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::read_to_string(base.join("SkyEye").join("token"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn http_request(method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let addr: SocketAddr = DAEMON_ADDR.parse().map_err(|e| format!("{e}"))?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));

    let tok = load_token();
    let body_str = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {DAEMON_ADDR}\r\nConnection: close\r\n"
    );
    if !tok.is_empty() {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n\r\n{}", body_str.len(), body_str));
    } else {
        req.push_str("\r\n");
    }

    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let (_, body_part) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "invalid HTTP response".to_string())?;
    serde_json::from_str(body_part.trim()).map_err(|e| format!("JSON parse error: {e}: {body_part}"))
}

fn ensure_daemon() -> Result<(), String> {
    if http_request("GET", "/status", None)
        .ok()
        .and_then(|v| v.get("ok").and_then(|b| b.as_bool()))
        .unwrap_or(false)
    {
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch skyeye daemon: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if http_request("GET", "/status", None)
            .ok()
            .and_then(|v| v.get("ok").and_then(|b| b.as_bool()))
            .unwrap_or(false)
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("skyeye daemon did not become ready in time".to_string())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "sky_status",
            "description": "Get SkyEye daemon status, pause state, policy_mode, screen size, and cursor.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "sky_windows",
            "description": "List visible desktop windows with hwnd, pid, title, and elevated flag.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "sky_ui",
            "description": "Query UIA control tree (redacts IsPassword fields). Supports window, hwnd, max, diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "max": { "type": "integer" },
                    "diff": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sky_act",
            "description": "Execute batched desktop actions (click, double_click, right_click, move, type, hotkey, click_id, launch, focus_window, close_window, wait_for_window, wait_for_ui, wait_for_ocr, wait_settle, sleep, say) with takeover, click rings, and loop guard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "actions": { "type": "array" },
                    "window": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "policy_mode": { "type": "string" }
                },
                "required": ["actions"]
            }
        },
        {
            "name": "sky_frame",
            "description": "Capture screen or window screenshot to JPEG.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "maxw": { "type": "integer" }
                }
            }
        },
        {
            "name": "sky_ocr",
            "description": "Run native Windows WinRT OCR on screen or window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "string" },
                    "query": { "type": "string" }
                }
            }
        },
        {
            "name": "sky_annotate",
            "description": "Draw a temporary bounding box and callout label on screen.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "w": { "type": "integer" },
                    "h": { "type": "integer" },
                    "label": { "type": "string" },
                    "color": { "type": "string" },
                    "duration_ms": { "type": "integer" }
                },
                "required": ["x", "y", "w", "h"]
            }
        },
        {
            "name": "sky_overlay",
            "description": "Get or update HUD overlay styles, themes, reactive presets, and knobs.",
            "inputSchema": { "type": "object", "properties": { "patch": { "type": "object" } } }
        },
        {
            "name": "sky_journal",
            "description": "Read recent entries from SkyEye's local JSONL audit journal.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer" } }
            }
        },
        {
            "name": "sky_hud",
            "description": "Display a floating typewriter text card or animated vector diagram next to the orb (mode: text | diagram | clear).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string" },
                    "title": { "type": "string" },
                    "text": { "type": "string" },
                    "diagram": { "type": "string" },
                    "nodes": { "type": "array" },
                    "edges": { "type": "array" },
                    "color": { "type": "string" },
                    "duration_ms": { "type": "integer" }
                },
                "required": ["mode"]
            }
        },
        {
            "name": "sky_xray",
            "description": "Toggle or inspect live X-Ray UIA inspector under cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sky_macro",
            "description": "Record, list, run, or delete SkyEye smart UIA+coordinate macros (action: start | stop | list | run | delete).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string" },
                    "name": { "type": "string" },
                    "save": { "type": "boolean" },
                    "steps": { "type": "array" },
                    "speed": { "type": "number" }
                },
                "required": ["action"]
            }
        }
    ])
}

fn enc_q(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    ensure_daemon()?;
    match name {
        "sky_status" => http_request("GET", "/status", None),
        "sky_windows" => http_request("GET", "/windows", None),
        "sky_ui" => {
            let max = args.get("max").and_then(|v| v.as_i64()).unwrap_or(120);
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).unwrap_or(0);
            let win = args.get("window").and_then(|v| v.as_str()).unwrap_or("");
            let diff = if args.get("diff").and_then(|v| v.as_bool()).unwrap_or(false) {
                "1"
            } else {
                "0"
            };
            http_request(
                "GET",
                &format!("/ui?max={max}&hwnd={hwnd}&diff={diff}&window={}", enc_q(win)),
                None,
            )
        }
        "sky_act" => http_request("POST", "/act", Some(args)),
        "sky_frame" => {
            let maxw = args.get("maxw").and_then(|v| v.as_i64()).unwrap_or(1280);
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).unwrap_or(0);
            let win = args.get("window").and_then(|v| v.as_str()).unwrap_or("");
            http_request(
                "GET",
                &format!("/frame?maxw={maxw}&hwnd={hwnd}&window={}", enc_q(win)),
                None,
            )
        }
        "sky_ocr" => {
            let win = args.get("window").and_then(|v| v.as_str()).unwrap_or("");
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            http_request(
                "GET",
                &format!("/ocr?window={}&query={}", enc_q(win), enc_q(q)),
                None,
            )
        }
        "sky_annotate" => http_request("POST", "/annotate", Some(args)),
        "sky_overlay" => {
            if let Some(patch) = args.get("patch").filter(|v| v.is_object()) {
                http_request("POST", "/overlay", Some(patch))
            } else {
                http_request("GET", "/overlay", None)
            }
        }
        "sky_journal" => {
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
            http_request("GET", &format!("/journal?limit={limit}"), None)
        }
        "sky_hud" => http_request("POST", "/hud", Some(args)),
        "sky_xray" => {
            if args.get("enabled").is_some() {
                http_request("POST", "/xray", Some(args))
            } else {
                http_request("GET", "/xray", None)
            }
        }
        "sky_macro" => {
            let act = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_ascii_lowercase();
            match act.as_str() {
                "start" => http_request("POST", "/macro/start", Some(&json!({}))),
                "stop" => http_request("POST", "/macro/stop", Some(args)),
                "list" => http_request("GET", "/macro/list", None),
                "run" => http_request("POST", "/macro/run", Some(args)),
                "delete" => http_request("POST", "/macro/delete", Some(args)),
                _ => Err(format!("unknown sky_macro action: {act}")),
            }
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

pub fn run_macro_cli(target: &str, speed: f32) -> i32 {
    if target.trim().is_empty() {
        eprintln!("Usage: skyeye.exe run <macro.json|name> [--speed <0.5..=5.0>]");
        return 1;
    }
    let payload = match crate::macro_rec::load_macro(target) {
        Ok(mf) => json!({ "steps": mf.steps, "speed": speed }),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if let Err(e) = ensure_daemon() {
        eprintln!("{e}");
        return 1;
    }
    match http_request("POST", "/macro/run", Some(&payload)) {
        Ok(res) => {
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string()));
            if res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("Macro run failed: {e}");
            1
        }
    }
}

pub fn run_mcp_stdio() -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let reader = BufReader::new(stdin.lock());

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

        if method == "notifications/initialized" || id.is_none() {
            continue;
        }

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "skyeye", "version": env!("CARGO_PKG_VERSION") }
                }
            }),
            "server/discover" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "name": "skyeye",
                    "version": env!("CARGO_PKG_VERSION"),
                    "tools": tool_definitions()
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(json!({}));
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                match call_tool(name, &args) {
                    Ok(res) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": res.to_string() }],
                            "isError": !res.get("ok").and_then(|b| b.as_bool()).unwrap_or(true)
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": json!({ "ok": false, "error": err }).to_string() }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            }),
        };

        if let Ok(line_out) = serde_json::to_string(&resp) {
            let _ = writeln!(out, "{line_out}");
            let _ = out.flush();
        }
    }
    0
}
