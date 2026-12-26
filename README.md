# SkyEye v3.0.0

Fast, local, zero-API-key Windows desktop control daemon + MCP server + native CLI (**single native Rust `.exe`**, 3.30 MB) and optional `skyeye-sense` audio/replay MCP server (`sense/`).

- **Zero Tkinter / zero C# / zero Python runtime required** for core desktop control, Cockpit Studio, X-Ray UIA inspector, Radial Orb Menu, Smart Macros, or stdio MCP.
- **Hardened localhost API** on `127.0.0.1:17777` (Bearer auth, loopback `Host` allowlist, strict `Origin`/`Sec-Fetch-Site` CSRF blocking).
- **Native Win32 + WinRT stack:** Live X-Ray `ElementFromPoint` inspector (`POST /xray`, `Ctrl+Shift+C` / middle-click `/act` JSON copy), right-click **6-wedge Radial Pie Menu**, UIA-resilient **Macro Recorder & Replay** (`/macro/*`, `skyeye.exe run`, `sky_macro`), event-driven waits (`wait_for_window`, `wait_for_ui`, `wait_for_ocr`), real-time **SSE telemetry** (`GET /events`), pure-Rust SHA-256 **self-updater** (`skyeye.exe update [--check]`), `HKCU\...\Run` **Launch at Startup**, `zero-prompt auto` defaults (`never_ask_approval: true`), free-floating **60 FPS 2D physics orb**, floating **text & vector diagram HUD cards** (`POST /hud`, `sky_hud`), and **Cockpit Studio** (`/studio`).

## Benchmarks: v1.0.0 (Python + C#) vs v2.0.0 (Native Rust)

| Metric | v1.0.0 (Python + FastUIA) | v2.0.0 (`skyeye.exe`) | Improvement |
|---|---:|---:|---:|
| Core test suite (21 tests) | `3.03 s` (16 tests) | **`3.14 s`** (21/21 pass) | v3.0.0 full suite |
| `/status` (keep-alive) | `0.34 ms` | **`0.25 ms`** | 1.4× faster |
| `/act` no-op (keep-alive) | `0.31 ms` | **`0.18 ms`** | **1.7× faster** |
| `/windows` | `1.19 ms` | **`0.38 ms`** | **3.1× faster** |
| `/ui` warm (avg) | `30.1 ms` | **`24.7 ms`** | 1.2× faster |
| `/frame` (`BitBlt` + JPEG 1280w) | — | **`43.0 ms`** | native Rust |
| `/ocr` (WinRT OCR) | `~93 ms` (Python) | **`118.4 ms`** | native Rust (in-daemon) |
| Core binary size | Python + `.NET` + `FastUIA.exe` | **`3.30 MB`** (`3,458,048` B, v3.0.0 full stack) | single `.exe` |

*Pure-RAM 30 FPS replay (`sense/`): `~151 ms` encode via `ddagrab` + `h264_nvenc` + WASAPI loopback audio.*

## Quick Start

### Option A: Prebuilt `skyeye.exe` (Recommended)
1. Download `skyeye.exe` (and optional `skyeye.exe.sha256`) from [GitHub Releases](../../releases).
2. Place `skyeye.exe` in the repo root (or next to your client).
3. Run:
   ```powershell
   .\skyeye.exe              # starts with native layered orb overlay
   .\skyeye.exe --no-overlay # headless mode
   ```

### Option B: Build from Source (Rust)
Requires Windows 10/11 (x64), Rust stable (`rustc`/`cargo`), and MSVC C++ Build Tools.
```powershell
cd skyeye-rs
cargo build --release
.\target\release\skyeye.exe
```

### Native CLI & MCP Subcommands (v3.0.0)
```powershell
.\skyeye.exe                          # start daemon with draggable physics orb, radial menu, HUD cards & tray
.\skyeye.exe --no-overlay             # start daemon headless
.\skyeye.exe doctor --json            # run DPI, UIA8 COM, WinRT OCR, BitBlt & port checks
.\skyeye.exe mcp                      # native Rust stdio JSON-RPC 2.0 MCP server (12 tools incl. sky_xray, sky_macro, sky_hud)
.\skyeye.exe connect antigravity      # merge skyeye MCP into Antigravity (or claude-code / cursor / codex; add --dry-run to preview)
.\skyeye.exe run my_macro.json        # execute a saved or exported macro JSON (--speed 0.5..=5.0)
.\skyeye.exe update --check           # check GitHub Releases for newer version (omit --check to SHA-256 verify & self-update)
```

### Legacy CLI (`sky.py`) & Python Fallback (v1.0.0)
The original Python + `FastUIA.cs` daemon (`daemon.py`) remains available as a fallback:
```powershell
pip install -r requirements.txt
$env:SKYEYE_USE_PYTHON = "1"
python daemon.py
```

## CLI Quick Commands
```powershell
python sky.py status                         # daemon status, screen size, UIA engine
python sky.py windows                        # list visible windows (with elevated flag)
python sky.py launch notepad                 # launch app detached
python sky.py focus "Notepad"                # instant Win32 focus/restore
python sky.py ui --window "Notepad" --max 60 # zero-screenshot UIA control tree
python sky.py run --stdin                    # batched JSON actions
python sky.py stop                           # shut down cleanly
```

## `skyeye-sense` MCP Server (`sense/`)
`sense/skyeye_bridge.py` automatically detects and launches `skyeye-rs/target/release/skyeye.exe` (or `./skyeye.exe`), falling back to `daemon.py` only when absent or when `SKYEYE_USE_PYTHON=1` is set.

```powershell
pip install -r requirements-sense.txt
```
*(Optional for replay MP4s: install `ffmpeg`/`ffprobe` on `PATH` with `ddagrab`/`gdigrab`; `h264_nvenc` is used when an NVIDIA GPU is available.)*

Add to your MCP client config:
```json
{
  "mcpServers": {
    "skyeye-sense": {
      "command": "python",
      "args": ["C:\\path\\to\\skyeye\\sense\\mcp_server.py"],
      "timeoutSeconds": 60
    }
  }
}
```

## Safety, Policy & Audit Journal (v2.4.0)
- **Zero Approval Prompts by Default (`never_ask_approval: true`, `policy_mode: "auto"`, `confirm_high_impact: false`):** Automation executes immediately without blocking Confirm Pills unless explicitly enabled by the user.
- **Instant Physical Takeover (`physical_takeover: true`):** Moving the physical mouse >30 px or pressing a physical key during `/act` immediately aborts the batch, releases held modifier keys (`Ctrl`/`Alt`/`Shift`/`Win`), sets status `paused_by_user`, and flashes amber (automatically ignored while dragging the orb itself).
- **Optional Policy Modes (`auto` / `guide` / `confirm`):** When `never_ask_approval` is disabled, `guide` (`dry_run`) draws `/annotate` boxes without injecting input and `confirm` renders a target-anchored native Confirm Pill (`WDA_EXCLUDEFROMCAPTURE`, 10s fail-closed countdown) that accepts **physical hardware input only** (`LLKHF_INJECTED` / `LLMHF_INJECTED` blocked).
- **Loop Guard & Password Redaction:** 3 consecutive identical side-effect ops within 10s with <0.25% frame delta trip `loop_guard_triggered: true`; `IsPassword` UIA elements are redacted to `"[REDACTED]"`.
- **Local JSONL Audit Journal (`GET /journal`):** Appends redacted step logs to `%LOCALAPPDATA%\SkyEye\journal\YYYY-MM-DD.jsonl` (rotated at 5 MB) and streams them to Studio's **Activity Log** tab.
- **On-Screen Annotations (`POST /annotate`) & Click Rings (`click_rings: true`):** Click-through neon bounding boxes + 450 ms expanding click rings, invisible to screen capture (`WDA_EXCLUDEFROMCAPTURE`).

## Draggable Physics Orb, Floating HUD Cards & Cockpit Studio (v2.4.0)

SkyEye's frosted-backdrop orb (`WDA_EXCLUDEFROMCAPTURE`, invisible to screenshots/recordings) is customizable live with zero restart, and persists all settings and named presets to `%LOCALAPPDATA%\SkyEye\ui.json` (auto-created with defaults if missing, 64 KiB read guard, atomic writes).

### Free-Floating Draggable Orb & 60 FPS 2D Bounce Physics
- **Drag & Throw (`free_move: true`, `physics: true`):** While idle, left-click and drag the orb anywhere (`pos_x`, `pos_y` saved automatically), or flick it to launch across the monitor with elastic screen-edge bounce shockwaves + spin boost (`bounciness`: `0.3..=0.95`, `friction`: `0.92..=0.995`, `gravity`: `0.0..=2.0`, quick corner snap presets, or `flick: [vx, vy]`).
- **Automation-Safe Click-Through:** `WS_EX_TRANSPARENT` is automatically re-applied to both the orb and HUD card during `/act` batches so automation clicks never hit SkyEye's own windows.

### Native Floating HUD Cards (`POST /hud`, `GET /hud`, MCP `sky_hud`)
- Pop-out frosted glass panels anchored beside the orb's live `(x, y)` coordinates (auto-flipping inside screen work area bounds, right-click to dismiss, `WDA_EXCLUDEFROMCAPTURE`):
  - **`mode: "text"`** — Live typewriter text rendering with word-wrap and clean auto-fade (`duration_ms`).
  - **`mode: "diagram"`** — Animated native ARGB vector flowcharts from structured `{nodes, edges}` or arrow syntax (`"User -> SkyEye -> Win32 UIA -> Notepad"` or multi-line `A -> B`).
  - **`mode: "clear"`** — Dismisses the floating card immediately.
  - All `POST /hud` payloads mirror live into Studio's **HUD Output & Diagrams** feed with interactive SVG rendering and 1-click Copy.

### 8 Native Overlay Styles (`style`)
| Style | Description |
|---|---|
| `jarvis` *(default)* | 140×152 concentric counter-rotating HUD rings + 17×17 LED dot-matrix sphere + 11-cell activity bar |
| `arc` | Segmented radial energy reactor core with rotating 30-tick reticle and smooth bloom |
| `ring` | Minimal ultra-thin neon halo ring with orbiting comet tail and breathing echo |
| `orb` | Compact floating plasma orb with internal interference filaments |
| `radar` | Sweeping sonar beam + concentric range rings + activity target blips |
| `matrix` | Circular digital-rain LED matrix core |
| `waveform` | Horizontal sci-fi oscilloscope trace + 19-band equalizer bars |
| `off` | Hidden / headless overlay (tray icon remains active so you can re-enable anytime) |

### Reactive Modes, Themes & Per-State Colors
- **Reactive Presets (`reactive_preset`):**
  - `theme` *(default)* — uses your chosen theme or custom hex accent.
  - `combat` — calm electric blue (`#00A8FF`) when idle → crimson red (`#FF2442`) when acting → gold when speaking.
  - `stealth` — dim silver (`#8899AA`) idle → bright cyan (`#00F0FF`) acting.
  - `overdrive` — emerald (`#00FF88`) idle → plasma magenta (`#FF00AA`) acting.
  - `rainbow` — continuous smooth RGB hue cycle.
- **Built-in Themes (`theme`) + Custom Accent (`accent`):** `cyber`, `crimson`, `amber`, `emerald`, `violet`, `mono`, or `"accent": "#RRGGBB"`.
- **Per-State Overrides (`state_colors`):** Independent `#RRGGBB` overrides for `idle`, `acting`, `speaking`, `paused`, and `stopped` (`null` falls back to active reactive preset/theme).

### Visual Knobs & Layout
- **Animation & FX:** `fps` (`15 | 30 | 60`), `speed` (`0.2..=3.0`), `acting_speed_boost` (`1.0..=5.0`, default `2.5`), `glow` (`0.0..=2.0`), `backdrop` (`true` default dark frosted disc), `click_rings` (`true`), `breathing`, `show_ticks`, `show_bar`, `rgb_cycle`, `action_flash`, and `idle_dim` (`0.1..=1.0`, default `0.90`).
- **Position & Sizing:** `position` (`top-right`, `top-left`, `top-center`, `bottom-right`, `bottom-left`, `bottom-center`), `margin_x` / `margin_y` (`0..=200` px), `scale` (`0.6`–`1.5`), `opacity` (`0.2`–`1.0`), plus named `presets` (`save_preset`, `load_preset`, `delete_preset`, `reset`).

### Embedded Live Cockpit Studio (`GET /studio`), X-Ray, Radial Menu, Macros & SSE (v3.0.0)
- **Live X-Ray UIA Inspector (`POST /xray`, `GET /xray`, MCP `sky_xray`):** Tracks the cursor at ~18 Hz calling `CUIAutomation8::ElementFromPoint`, drawing a click-through `WDA_EXCLUDEFROMCAPTURE` neon box + floating tooltip (`Name`, `ControlType`, `AutomationId`, `Window`, `(x, y)`, with `IsPassword` redacted to `"[REDACTED]"`). Pressing `Ctrl+Shift+C` or middle-clicking copies a ready-to-run `/act` JSON click step and flashes a green ring.
- **6-Wedge Radial Orb Pie Menu (`radial.rs`):** Right-click directly on the floating orb to open an animated 6-wedge menu (**Studio**, **X-Ray**, **Record**, **Quick OCR**, **Gravity**, **Pause / Resume**).
- **Smart Macro Recorder (`POST /macro/start`, `POST /macro/stop`, `GET /macro/list`, `POST /macro/run`, `skyeye.exe run`, MCP `sky_macro`):** Records physical clicks/hotkeys/type bursts, resolves UIA element targets on click, replays with UIA -> relative window -> raw coord fallback at `0.5x–5.0x` speed, and manages saved macros in `%LOCALAPPDATA%\SkyEye\macros\` and Cockpit Studio's **Macros** tab.
- **Event-Driven Wait Ops (`/act`):** `wait_for_window`, `wait_for_ui`, and `wait_for_ocr` eliminate blind sleeps.
- **Real-Time SSE Telemetry (`GET /events`):** Bearer-authenticated SSE stream driving instant updates in Cockpit Studio (active window title, `/act` latency, X-Ray target, macro steps, HUD cards, and overlay config).
- **Self-Updater & Startup (`skyeye.exe update [--check]`, `launch_at_startup`):** Verifies SHA-256 checksums via WinHTTP + pure Rust SHA-256 before Windows rename-on-replace; toggles `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SkyEye`.
- **Security:** `/act`, `/ui`, `/frame`, `/ocr`, `/launch`, `/stop`, and `/status` block **any** `Origin` or `Sec-Fetch-Site` header (`403`). Exact `Origin: http://127.0.0.1:<port>` (`Sec-Fetch-Site: same-origin`) is permitted **only** on `/overlay`, `/overlay/preview`, `/hud`, `/xray`, `/events`, `/macro/*`, and `/journal`, and always requires constant-time Bearer auth (`401`).

### `/overlay` HTTP Endpoints (Bearer Auth Required)
- **`GET /overlay`** — Returns `config` plus supported `styles`, `themes`, `reactive_presets`, `positions`, `fps_options`, and parameter ranges.
- **`POST /overlay`** — Live-updates any subset of visual knobs, `state_colors`, or `save_preset`/`load_preset`/`delete_preset`/`reset` and saves atomically to `ui.json`.
- **`POST /overlay/preview`** — Temporarily previews `{ "state": "idle|acting|speaking|paused|stopped", "duration_ms": 2000 }` on the live HUD.

## Architecture
### Native Rust Core (`skyeye-rs/`)
- `src/main.rs` — Hardened `axum` HTTP/1.1 server (`127.0.0.1:17777`) + CLI dispatch (`doctor`, `mcp`, `connect`, `run`, `update`), `/status`, `/studio`, `/events`, `/xray`, `/macro/*`, `/windows`, `/ui`, `/frame`, `/ocr`, `/launch`, `/wait_change`, `/act`, `/annotate`, `/hud`, `/journal`, `/say`, `/overlay`, `/overlay/preview`, `/pause`, `/resume`, `/stop`.
- `src/studio.html` — Embedded zero-dep dark **Cockpit Studio** with SSE telemetry, Live Canvas Preview, X-Ray Inspector, **Macros** editor tab, **HUD Output & Diagrams** SVG feed, and **Activity Log** tab served at `/studio`.
- `src/xray.rs` — Live ~18 Hz cursor `ElementFromPoint` inspector + `Ctrl+Shift+C`/middle-click `/act` clipboard copier.
- `src/radial.rs` — Native 6-wedge animated radial pie menu (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE`) triggered on orb right-click.
- `src/macro_rec.rs` — Low-level hook smart macro recorder + UIA-resilient replay engine (`%LOCALAPPDATA%\SkyEye\macros\`).
- `src/updater.rs` — WinHTTP + pure-Rust FIPS 180-4 SHA-256 GitHub Releases self-updater (`skyeye.exe update [--check]`).
- `src/overlay.rs` — Frosted-backdrop draggable 2D physics orb (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE`, click-through during `/act`) with 8 styles, 6 themes, 5 reactive presets, per-state `#RRGGBB` overrides, bounce shockwaves, and atomic `ui.json` persistence.
- `src/hud_card.rs` — Orb-anchored native floating HUD card rendering live typewriter text and animated vector diagrams (`POST /hud`, `GET /hud`, `sky_hud`).
- `src/annotate.rs` — Click-through `WDA_EXCLUDEFROMCAPTURE` annotation boxes (`/annotate`) and 450 ms expanding click rings.
- `src/confirm.rs` — Target-anchored native Confirm Pill blocking synthetic/injected input via temporary low-level hooks.
- `src/policy.rs` — Loop guard, high-impact classification, and action summaries.
- `src/journal.rs` — 5 MB rotating JSONL audit journal (`%LOCALAPPDATA%\SkyEye\journal\YYYY-MM-DD.jsonl`).
- `src/cli.rs` & `src/mcp.rs` — Native `doctor --json`, `connect <agent>`, and stdio JSON-RPC 2.0 `mcp` server.
- `src/tray.rs` — Lightweight native Win32 system tray icon & context menu (`Shell_NotifyIconW` + `CreatePopupMenu` + `ShellExecuteW`).
- `src/uia.rs` — Dedicated COM MTA worker owning `CUIAutomation8` with `IsPassword` redaction, generation-scoped refs, and `diff=1`.
- `src/win32.rs` — DPI-aware window enumeration, UIPI elevation check, focus/close (retry + Alt fallback), virtual-screen clicks, modifier release, and `EM_REPLACESEL` Notepad typing.
- `src/esc.rs` — Double-`Esc` emergency pause + physical mouse/keyboard takeover monitor.
- `src/capture.rs` & `src/ocr.rs` — `BitBlt` + JPEG `/frame` and native WinRT OCR.

### Perception & MCP (`sense/`)
- `sense/mcp_server.py`, `sense/capture.py`, `sense/ocr.py`, `sense/skyeye_bridge.py`

## Testing
```powershell
# Test Rust v2.0.0 binary
$env:SKYEYE_BIN = "skyeye-rs\target\release\skyeye.exe"
python tests/test_skyeye.py

# Test skyeye-sense MCP server (auto-uses skyeye.exe; offline-safe by default)
python sense/test_sense.py
```
Set `$env:SKYEYE_ONLINE_TESTS = "1"` to enable tests that download `faster-whisper` models from Hugging Face.

## Safety
- **Loopback + constant-time Bearer auth + CSRF protection** (`403` on non-loopback `Host`, `Origin`, or `Sec-Fetch-Site`).
- **Double-`Esc`** pauses automation immediately from any app.
- **On-demand lifecycle:** zero idle CPU/GPU when stopped.

## License
[MIT](LICENSE) © 2026 Ashwin Garg
