# SkyEye v3.0.0

[![Release](https://img.shields.io/github/v/release/Volo-Mori/skyeye?style=flat-square&color=22d3ee)](https://github.com/Volo-Mori/skyeye/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/Volo-Mori/skyeye/release.yml?branch=main&style=flat-square&label=CI)](https://github.com/Volo-Mori/skyeye/actions)
[![Rust](https://img.shields.io/badge/Rust-native%20Win32%20%2B%20WinRT-orange?style=flat-square)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-green?style=flat-square)](LICENSE)
[![Binary Size](https://img.shields.io/badge/skyeye.exe-3.31%20MB-10b981?style=flat-square)](https://github.com/Volo-Mori/skyeye/releases/latest)
[![Glama MCP server](https://glama.ai/mcp/servers/Volo-Mori/skyeye/badges/score.svg)](https://glama.ai/mcp/servers/Volo-Mori/skyeye)

**Fast, local, zero-API-key Windows desktop control for AI agents and humans — packed into a single 3.31 MB native Rust executable.**
No Electron, no Tkinter, no .NET, and no Python runtime required for core desktop automation, MCP, X-Ray UIA inspection, smart macros, or the embedded Cockpit Studio.

<p align="center">
  <a href="https://github.com/Volo-Mori/skyeye/releases/download/v3.0.0/skyeye_v3_demo.mp4">
    <img src="assets/skyeye-hero.png" alt="SkyEye v3.0.0 — live X-Ray UIA inspector tooltip and floating 60 FPS JARVIS orb overlay" width="854" />
  </a>
  <br />
  <sub><a href="https://github.com/Volo-Mori/skyeye/releases/download/v3.0.0/skyeye_v3_demo.mp4">Watch full 1080p 30 FPS demo (1.97 MB MP4)</a></sub>
</p>

---

## Benchmarks (v1.0.0 Python + C# vs v3.0.0 Native Rust)

*Measured on Windows 11 (5-run medians unless noted; live overlay enabled at 30 FPS).*

| Metric | v1.0.0 (Python + `FastUIA.exe`) | **v3.0.0 (`skyeye.exe`)** | Notes |
|---|---:|---:|---|
| Core binary size | Python + `.NET` + `FastUIA.exe` | **`3.31 MB`** (`3,470,848` B) | Single portable `.exe` |
| Cold start to `/status` | — | **`520.85 ms`** | Default live-overlay mode |
| Idle memory (working set) | — | **`16.91 MB`** | With tray, SSE & HUD orb |
| Idle CPU (30 FPS HUD orb) | — | **`0.39%`** | Zero GPU overhead when idle |
| `GET /status` (keep-alive) | `0.34 ms` | **`0.18 ms`** | **1.9× faster** |
| `GET /windows` | `1.19 ms` | **`36.40 ms`** | Includes live UIPI `elevated` checks |
| `POST /act` no-op (overlay on) | `0.31 ms` | **`1.30 ms`** | Lock-free click-through toggle |
| `POST /act` 356-char Win11 Notepad type | — | **`127.17 ms`** | Lossless `EM_REPLACESEL` (5/5 OK) |
| `GET /ui` cold walk (26 controls) | — | **`52.49 ms`** | `CUIAutomation8` tree walk |
| `GET /ui` warm walk | `30.1 ms` | **`27.73 ms`** | With `IsPassword` redaction |
| `GET /frame` (`BitBlt` + JPEG 1280w) | — | **`35.05 ms`** | On-demand native Rust encode |
| `GET /ocr` (native WinRT OCR) | `~93 ms` (Python) | **`69.64 ms`** | **1.3× faster**, in-daemon |
| `POST /act` `wait_for_window` | — | **`34.90 ms`** | Event-driven (5/5 OK) |
| `POST /act` `wait_for_ui` | — | **`14.45 ms`** | Event-driven (5/5 OK) |
| `POST /hud` vector diagram render | — | **`0.31 ms`** | Orb-anchored glass card |
| `skyeye.exe doctor --json` | — | **`55.11 ms`** | Full COM/OCR/BitBlt health check |
| Pure-RAM 30 FPS replay (`sense/`) | — | **`110.3 ms` encode** | `ddagrab` + `h264_nvenc` + WASAPI |

### Verified Test Suite Summary
- **`cargo clippy --all-targets -- -D warnings`:** `0` warnings, `0` errors
- **`cargo test` (Rust unit tests):** **`8 / 8` passed** (`0.34 s`)
- **`tests/test_skyeye.py` (integration + CSRF + SSE + CLI):** **`21 / 21` passed** (`2.79 s`)
- **`sense/test_sense.py` (audio/video replay + OCR + MCP, offline default):** **`9` passed, `1` online test skipped** (`22.80 s`)

---

## What You Can Actually Use SkyEye For

- **Give Claude Code, Cursor, Codex, or Antigravity real Windows control in one command:** Run `skyeye.exe connect cursor` (or `claude-code`, `codex`, `antigravity`) and your agent gets 12 native stdio MCP tools with zero Python setup.
- **Automate legacy Win32 and WinUI apps without fragile screenshot loops:** Drive Notepad, File Explorer, CAD tools, DAWs, and installers using cached `CUIAutomation8` element refs, `diff=1` delta walks, lossless Win11 Notepad `EM_REPLACESEL` typing, and event-driven `wait_for_window` / `wait_for_ui` / `wait_for_ocr`.
- **Record resilient UIA macros once and replay them at up to 5× speed:** Capture real clicks, hotkeys, and typing bursts, enrich clicks with live `ElementFromPoint` metadata (with relative-coordinate fallback), and trigger them anytime via Cockpit Studio, `skyeye.exe run <macro.json>`, or MCP `sky_macro`.
- **X-Ray inspect any Windows app on hover:** Flip on Live X-Ray (`Ctrl+Shift+C` or middle-click) to see `Name`, `ControlType`, `AutomationId`, `Window`, and `(x, y)` in a capture-invisible tooltip and copy a ready-to-run `/act` JSON click step straight to your clipboard.
- **Run live agent HUDs with instant human takeover:** Watch a draggable 60 FPS physics orb change color from idle blue to acting red, pop typewriter notes and animated vector diagrams beside it via `POST /hud` / `sky_hud`, and yank control back instantly just by moving your physical mouse or pressing a key (`paused_by_user` + modifier release).

---

## Quick Start

1. **Download** `skyeye.exe` (and `skyeye.exe.sha256`) from [GitHub Releases](https://github.com/Volo-Mori/skyeye/releases/latest).
2. **Verify your system:**
   ```powershell
   .\skyeye.exe doctor --json
   ```
3. **Connect your AI client** (creates a `.bak` backup first; add `--dry-run` to preview):
   ```powershell
   .\skyeye.exe connect antigravity   # or: claude-code | cursor | codex
   ```
4. **Launch SkyEye:**
   ```powershell
   .\skyeye.exe
   ```
   **Right-click the floating orb** for the **6-wedge Radial Pie Menu** (**Studio**, **X-Ray**, **Record**, **Quick OCR**, **Gravity**, **Pause / Resume**), or right-click the system tray icon → **Open HUD Studio...** for the full live **Cockpit Studio**.

---

## CLI & Native MCP Commands

```powershell
.\skyeye.exe                          # Start daemon with draggable physics orb, radial menu & tray
.\skyeye.exe --no-overlay             # Start headless (no orb/overlay windows)
.\skyeye.exe doctor --json            # Check DPI, CUIAutomation8 COM, WinRT OCR, BitBlt & port 17777
.\skyeye.exe mcp                      # Run native Rust stdio JSON-RPC 2.0 MCP server (12 tools)
.\skyeye.exe connect <agent>          # Merge skyeye MCP into antigravity | claude-code | cursor | codex
.\skyeye.exe run <macro.json|name>    # Replay a saved/exported macro (--speed 0.5..=5.0)
.\skyeye.exe update --check           # Check GitHub Releases for a newer version
.\skyeye.exe update                   # Download, SHA-256 verify, and rename-on-replace self-update
```

**12 built-in MCP tools (`skyeye.exe mcp`):** `sky_status`, `sky_windows`, `sky_ui`, `sky_act`, `sky_frame`, `sky_ocr`, `sky_annotate`, `sky_overlay`, `sky_journal`, `sky_hud`, `sky_xray`, and `sky_macro`.

### Optional `skyeye-sense` Audio / 30 FPS Replay MCP (`sense/`)
For continuous pure-RAM 30 FPS video + WASAPI loopback audio replays (`ddagrab` + `h264_nvenc` + `ffmpeg`), install `requirements-sense.txt` and register `sense/mcp_server.py`. `sense/skyeye_bridge.py` auto-detects and launches `skyeye.exe`, falling back to `daemon.py` only if absent or when `SKYEYE_USE_PYTHON=1`.

---

## Key Features

### Live X-Ray Inspector, Radial Orb Menu & Smart Macros
- **Live X-Ray (`POST /xray`, `GET /xray`, `sky_xray`):** ~18 Hz cursor tracker calling `CUIAutomation8::ElementFromPoint`, drawing a click-through `WDA_EXCLUDEFROMCAPTURE` neon box + tooltip (`Name`, `ControlType`, `AutomationId`, `Window`, `(x, y)`), redacting `IsPassword` fields to `"[REDACTED]"`. Press `Ctrl+Shift+C` or middle-click to copy a ready-to-use `/act` JSON click step.
- **6-Wedge Radial Pie Menu (`radial.rs`):** Right-click directly on the orb to pop an animated native pie menu (**Studio**, **X-Ray**, **Record** with pulsing red indicator, **Quick OCR** to floating HUD card, **Gravity** Zero-G ↔ bounce toggle, **Pause / Resume**).
- **Smart Macro Recorder (`macro_rec.rs`):** Low-level `WH_MOUSE_LL` + `WH_KEYBOARD_LL` hooks active only during recording (filtering injected events, skipping keystrokes into `IsPassword` fields, strict `[a-zA-Z0-9_-]` filenames, unhooked on stop/shutdown). Replay resolves UIA target → relative window coords → raw coords at `0.5×–5.0×` speed.

### Event-Driven Waits & Real-Time SSE Telemetry
- **`/act` wait ops:** `wait_for_window`, `wait_for_ui`, and `wait_for_ocr` replace blind sleeps with clean deadline-bounded polling (`50–30,000 ms`, default `5,000 ms`).
- **Live SSE (`GET /events`):** Bearer-authenticated event stream pushing window changes, `/act` latency, X-Ray hover targets, macro steps, HUD cards, and overlay updates straight into Cockpit Studio.

### Draggable 2D Physics Orb, Floating HUD Cards & Cockpit Studio
- **8 native overlay styles:** `jarvis`, `arc`, `ring`, `orb`, `radar`, `matrix`, `waveform`, `off`.
- **6 themes & 5 reactive presets:** `cyber`, `crimson`, `amber`, `emerald`, `violet`, `mono` plus `theme`, `combat` (blue idle → red acting), `stealth`, `overdrive`, `rainbow`, and per-state `#RRGGBB` overrides.
- **60 FPS 2D physics:** Grab, drag, and flick the orb across the screen (`free_move`, `physics`, `bounciness`, `friction`, `gravity`); click-through (`WS_EX_TRANSPARENT`) is re-applied automatically via lock-free atomic flags during `/act` batches.
- **Floating HUD cards (`POST /hud`, `GET /hud`, `sky_hud`):** Orb-anchored typewriter text cards and animated vector flowcharts (`"User -> SkyEye -> Win32 UIA -> Notepad"` or `{nodes, edges}`), mirrored as interactive SVGs inside Cockpit Studio.
- **Launch at Startup:** Optional `launch_at_startup` toggle in Tray & Studio writing only `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SkyEye` (zero UAC).

---

<details>
<summary><strong>Security &amp; Privacy Model</strong></summary>

- **Loopback + Constant-Time Bearer Auth:** Bound strictly to `127.0.0.1:17777`; every protected endpoint verifies a per-session 256-bit Bearer token in constant time (`subtle::ConstantTimeEq`).
- **Strict CSRF / Origin Isolation:**
  - Dangerous execution and destructive routes (`/act`, `/macro/run`, `/macro/delete`, `/launch`, `/stop`, `/ui`, `/frame`, `/ocr`) reject **any** browser `Origin` or `Sec-Fetch-Site` header with **HTTP `403`**.
  - Read/UI-safe Studio routes (`/overlay`, `/overlay/preview`, `/hud`, `/xray`, `/events`, `/macro/list`, `/macro/start`, `/macro/stop`, `GET /journal`) allow **only** exact `Origin: http://127.0.0.1:17777` + `Sec-Fetch-Site: same-origin` alongside valid Bearer auth.
- **Zero-Prompt Defaults & Physical Takeover:** `never_ask_approval: true`, `policy_mode: "auto"`, and `confirm_high_impact: false` by default for frictionless local automation; moving the physical mouse >30 px or pressing a key during `/act` immediately aborts (`paused_by_user`) and releases held modifiers. Double-`Esc` pauses globally. Optional `confirm` / `guide` modes and physical-only Confirm Pill are available in Studio/Tray.
- **Credential & Path Protection:** `IsPassword` UIA fields are redacted to `"[REDACTED]"` in `/ui`, X-Ray, and logs, and skipped entirely during macro keystroke recording. Macro names enforce strict `[a-zA-Z0-9_-]` (no `..` traversal). Settings (`ui.json`), macros, and 5 MB rotating JSONL journals stay strictly under `%LOCALAPPDATA%\SkyEye\`.
- **Hardened Self-Updater (`updater.rs`):** Strict default WinHTTP TLS validation (zero `SECURITY_FLAG_IGNORE_*` flags), manual redirect handling restricted to `api.github.com`, `github.com`, `objects.githubusercontent.com`, and `release-assets.githubusercontent.com`, size caps, and fail-closed pure-Rust SHA-256 verification before binary swap.
- **Capture-Invisible Overlays:** Every HUD, X-Ray, radial menu, annotation, Confirm Pill, and HUD card window sets `WDA_EXCLUDEFROMCAPTURE` by default (`capture_visible: false`, never persisted across restarts — flip `true` via `/overlay` only when recording a demo).

</details>

---

## Build from Source

Requires Windows 10/11 (x64), Rust stable, and MSVC C++ Build Tools.

```powershell
cd skyeye-rs
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
.\target\release\skyeye.exe
```

<details>
<summary><strong>Architecture (<code>skyeye-rs/src/</code>)</strong></summary>

| File | Responsibility |
|---|---|
| `main.rs` | Hardened `axum` server, CSRF/auth middleware, SSE `/events`, CLI dispatch |
| `studio.html` | Embedded zero-dep dark Cockpit Studio (SSE, Canvas preview, X-Ray, Macros, HUD, Journal) |
| `overlay.rs` | 8-style frosted orb HUD, 60 FPS 2D physics, atomic `ui.json` persistence |
| `hud_card.rs` | Orb-anchored typewriter text & animated vector diagram glass cards |
| `radial.rs` | Right-click 6-wedge animated radial pie menu |
| `xray.rs` | ~18 Hz cursor `ElementFromPoint` inspector + `/act` JSON clipboard copy |
| `macro_rec.rs` | Low-level hook macro recorder + UIA-resilient replay engine |
| `annotate.rs` | Click-through annotation boxes, X-Ray box/tooltip, 450 ms click rings |
| `actions.rs` | `/act` executor + `wait_for_window`, `wait_for_ui`, `wait_for_ocr` |
| `uia.rs` | Dedicated COM MTA `CUIAutomation8` worker with `IsPassword` redaction |
| `win32.rs` | DPI, elevation/UIPI checks, focus/close, `EM_REPLACESEL`, clipboard, Run key |
| `capture.rs` & `ocr.rs` | `BitBlt` + JPEG `/frame` and native WinRT OCR |
| `confirm.rs`, `policy.rs`, `esc.rs` | Confirm Pill (opt-in), loop guard, double-`Esc`, physical takeover |
| `journal.rs`, `tray.rs`, `cli.rs`, `mcp.rs`, `updater.rs` | JSONL audit log, Win32 tray, `doctor`/`connect`, 12-tool MCP, SHA-256 updater |

</details>

### Running Tests
```powershell
$env:SKYEYE_BIN = "skyeye-rs\target\release\skyeye.exe"
python tests\test_skyeye.py
python sense\test_sense.py   # offline default; set SKYEYE_ONLINE_TESTS=1 for Whisper
```

## License
[MIT](LICENSE) © 2026 Ashwin Garg
