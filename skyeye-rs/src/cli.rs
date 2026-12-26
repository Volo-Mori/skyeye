use std::path::PathBuf;

use serde_json::{Map, Value, json};
use windows::Media::Ocr::OcrEngine;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation};

use crate::{capture, win32};

pub fn run_doctor(as_json: bool) -> i32 {
    win32::init_dpi_and_elevation();
    let exe_path = std::env::current_exe().ok();
    let binary_bytes = exe_path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);

    let elevated = win32::is_self_elevated();

    let uia_com_ok = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let ok = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .is_ok();
        CoUninitialize();
        ok
    };

    let winrt_ocr_ok = OcrEngine::TryCreateFromUserProfileLanguages().is_ok();

    let (bitblt_ok, screen) = match capture::capture_bgra(0) {
        Ok(f) => (true, [f.width as i32, f.height as i32]),
        Err(_) => (false, [0, 0]),
    };

    let daemon_running = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], 17777)),
        std::time::Duration::from_millis(250),
    )
    .is_ok();
    let port_available = if daemon_running {
        false
    } else {
        std::net::TcpListener::bind("127.0.0.1:17777").is_ok()
    };

    let ok = uia_com_ok && bitblt_ok && (daemon_running || port_available);
    let report = json!({
        "ok": ok,
        "version": env!("CARGO_PKG_VERSION"),
        "binary_path": exe_path.map(|p| p.to_string_lossy().to_string()),
        "binary_bytes": binary_bytes,
        "dpi_aware": true,
        "elevated": elevated,
        "uia_com": uia_com_ok,
        "winrt_ocr": winrt_ocr_ok,
        "bitblt_capture": bitblt_ok,
        "screen": screen,
        "port_17777": {
            "daemon_running": daemon_running,
            "port_available": port_available,
        }
    });

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string())
        );
    } else {
        println!("SkyEye Doctor v{}: ok={ok}", env!("CARGO_PKG_VERSION"));
        println!("  Binary: {} bytes", binary_bytes);
        println!("  UIA8 COM: {uia_com_ok} | WinRT OCR: {winrt_ocr_ok} | BitBlt: {bitblt_ok} ({}x{})", screen[0], screen[1]);
        println!("  Elevated: {elevated} | Port 17777: running={daemon_running}, free={port_available}");
    }
    if ok { 0 } else { 1 }
}

fn user_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn run_connect(agent: &str, dry_run: bool) -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "skyeye.exe".to_string());
    let key = agent.trim().to_ascii_lowercase();

    if key == "codex" {
        let cfg_path = user_home().join(".codex").join("config.toml");
        let exe_escaped = exe.replace('\\', "\\\\");
        let snippet = format!("\n[mcp_servers.skyeye]\ncommand = \"{exe_escaped}\"\nargs = [\"mcp\"]\n");
        if dry_run {
            println!("Target: {}", cfg_path.display());
            println!("{snippet}");
            return 0;
        }
        if let Some(p) = cfg_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        if existing.contains("[mcp_servers.skyeye]") {
            println!("Already configured in {}", cfg_path.display());
            return 0;
        }
        if cfg_path.exists() {
            let _ = std::fs::copy(&cfg_path, cfg_path.with_extension("toml.bak"));
        }
        let next = format!("{existing}{snippet}");
        let tmp = cfg_path.with_extension("toml.tmp");
        if std::fs::write(&tmp, next).is_err() || std::fs::rename(&tmp, &cfg_path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("Failed to update {}", cfg_path.display());
            return 1;
        }
        println!("Connected skyeye MCP to {}", cfg_path.display());
        return 0;
    }

    let (cfg_path, root_key) = match key.as_str() {
        "antigravity" => (user_home().join(".gemini").join("antigravity").join("mcp_config.json"), "mcpServers"),
        "claude-code" => (user_home().join(".claude.json"), "mcpServers"),
        "cursor" => (user_home().join(".cursor").join("mcp.json"), "mcpServers"),
        _ => {
            eprintln!("Unsupported target '{agent}'. Expected: antigravity, claude-code, cursor, or codex");
            return 1;
        }
    };

    let entry = json!({
        "command": exe,
        "args": ["mcp"]
    });

    if dry_run {
        let preview = json!({ root_key: { "skyeye": entry } });
        println!("Target: {}", cfg_path.display());
        println!("{}", serde_json::to_string_pretty(&preview).unwrap_or_default());
        return 0;
    }

    if let Some(p) = cfg_path.parent() {
        let _ = std::fs::create_dir_all(p);
    }

    let mut root_obj: Map<String, Value> = if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    let servers_val = root_obj
        .entry(root_key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(servers) = servers_val.as_object_mut() else {
        eprintln!("Existing '{root_key}' in {} is not a JSON object", cfg_path.display());
        return 1;
    };
    servers.entry("skyeye".to_string()).or_insert(entry);

    if cfg_path.exists() {
        let _ = std::fs::copy(&cfg_path, cfg_path.with_extension("json.bak"));
    }
    let out = serde_json::to_string_pretty(&Value::Object(root_obj)).unwrap_or_default();
    let tmp = cfg_path.with_extension("json.tmp");
    if std::fs::write(&tmp, out).is_err() || std::fs::rename(&tmp, &cfg_path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("Failed to write {}", cfg_path.display());
        return 1;
    }
    println!("Connected skyeye MCP to {}", cfg_path.display());
    0
}
