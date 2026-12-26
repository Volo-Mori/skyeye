# SkyEye v2.2.0

Fast, local, zero-API-key Windows desktop control daemon (**2.14 MB single native Rust `.exe`**) + MCP screen/audio perception server (`skyeye-sense`).

- **Zero Tkinter / zero C# / zero Python runtime required** for core desktop control.
- **Hardened localhost API** on `127.0.0.1:17777` (Bearer auth, loopback `Host` allowlist, strict `Origin`/`Sec-Fetch-Site` CSRF blocking).
- **Native Win32 + WinRT stack:** `CUIAutomation8` tree walks with generation-scoped refs, batched `SendInput` Unicode typing/clicks (including lossless Win11 Notepad `EM_REPLACESEL`), customizable 8-style `UpdateLayeredWindow` HUD (`WDA_EXCLUDEFROMCAPTURE`) + embedded zero-dep **HUD Studio** (`/studio`) + native Win32 system tray menu, double-`Esc` pause, `BitBlt` + JPEG `/frame`, and `windows::Media::Ocr`.

## Benchmarks: v1.0.0 (Python + C#) vs v2.0.0 (Native Rust)

| Metric | v1.0.0 (Python + FastUIA) | v2.0.0 (`skyeye.exe`) | Improvement |
|---|---:|---:|---:|
| Core test suite (16 tests) | `3.03 s` | **`0.64 s`** | **4.7× faster** |
| `/status` (keep-alive) | `0.34 ms` | **`0.25 ms`** | 1.4× faster |
| `/act` no-op (keep-alive) | `0.31 ms` | **`0.18 ms`** | **1.7× faster** |
| `/windows` | `1.19 ms` | **`0.38 ms`** | **3.1× faster** |
| `/ui` warm (avg) | `30.1 ms` | **`24.7 ms`** | 1.2× faster |
| `/frame` (`BitBlt` + JPEG 1280w) | — | **`43.0 ms`** | native Rust |
| `/ocr` (WinRT OCR) | `~93 ms` (Python) | **`118.4 ms`** | native Rust (in-daemon) |
| Core binary size | Python + `.NET` + `FastUIA.exe` | **`2.14 MB`** (v2.2.0 w/ HUD Studio + tray) | single `.exe` |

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

### Python Fallback (Legacy v1.0.0)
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

## Customizable HUD, Embedded Studio & `/overlay` API (v2.2.0)

SkyEye's click-through HUD (`WS_EX_TRANSPARENT` + `WDA_EXCLUDEFROMCAPTURE`, invisible to screenshots/recordings) is customizable live with zero restart, and persists all settings and named presets to `%LOCALAPPDATA%\SkyEye\ui.json` (auto-created with defaults if missing, 64 KiB read guard, atomic writes).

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
- **Animation & FX:** `fps` (`15 | 30 | 60`), `speed` (`0.2..=3.0`), `acting_speed_boost` (`1.0..=5.0`, default `2.5`), `glow` (`0.0..=2.0`), `breathing`, `show_ticks`, `show_bar`, `rgb_cycle`, `action_flash` (shockwave ripple on `/act`), and `idle_dim` (`0.1..=1.0`, dims after >3s idle and snaps to full `opacity` when acting).
- **Position & Sizing:** `position` (`top-right`, `top-left`, `top-center`, `bottom-right`, `bottom-left`, `bottom-center`), `margin_x` / `margin_y` (`0..=200` px), `scale` (`0.6`–`1.5`), `opacity` (`0.2`–`1.0`), plus named `presets` (`save_preset`, `load_preset`, `delete_preset`, `reset`).

### Embedded Live HUD Studio (`GET /studio`) & Tray Menu
- **Right-click the SkyEye system tray icon** and click **Open HUD Studio...** (opens `http://127.0.0.1:17777/studio#<bearer_token>` in your default browser), or switch **Style**, **Reactive Mode**, **Theme**, **Position**, **Scale**, **Opacity**, **Pause/Resume**, or **Quit** directly from the tray.
- **Security:** `/act`, `/ui`, `/frame`, `/ocr`, `/launch`, `/stop`, and `/status` continue to block **any** `Origin` or `Sec-Fetch-Site` header (`403`). Exact `Origin: http://127.0.0.1:<port>` (`Sec-Fetch-Site: same-origin`) is permitted **only** on `GET/POST /overlay` and `POST /overlay/preview`, and still requires a valid constant-time Bearer token (`401`) with a 16 KiB body cap.

### `/overlay` HTTP Endpoints (Bearer Auth Required)
- **`GET /overlay`** — Returns `config` plus supported `styles`, `themes`, `reactive_presets`, `positions`, `fps_options`, and parameter ranges.
- **`POST /overlay`** — Live-updates any subset of visual knobs, `state_colors`, or `save_preset`/`load_preset`/`delete_preset`/`reset` and saves atomically to `ui.json`.
- **`POST /overlay/preview`** — Temporarily previews `{ "state": "idle|acting|speaking|paused|stopped", "duration_ms": 2000 }` on the live HUD.

## Architecture
### Native Rust Core (`skyeye-rs/`)
- `src/main.rs` — Hardened `axum` HTTP/1.1 keep-alive server (`127.0.0.1:17777`), Bearer auth (`%LOCALAPPDATA%\SkyEye\token`), `/status`, `/studio`, `/windows`, `/ui`, `/frame`, `/ocr`, `/launch`, `/wait_change`, `/act`, `/say`, `/overlay`, `/overlay/preview`, `/pause`, `/resume`, `/stop`.
- `src/studio.html` — Embedded zero-dependency dark-mode HUD Studio UI served at `/studio`.
- `src/uia.rs` — Dedicated COM MTA worker owning `CUIAutomation8` with `CacheRequest` batching, generation-scoped refs (`g{gen}:{id}`), and `diff=1` delta mode.
- `src/win32.rs` — DPI-aware window enumeration, UIPI elevation check, focus/close (with retry + Alt foreground-lock fallback), virtual-screen mouse clicks, and chunked `SendInput` Unicode typing/hotkeys + lossless Win11 Notepad `EM_REPLACESEL`.
- `src/overlay.rs` — Click-through layered HUD engine (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE`) with 8 styles, 6 themes, 5 reactive presets, per-state `#RRGGBB` overrides, shockwave flash, named presets, and `%LOCALAPPDATA%\SkyEye\ui.json` atomic persistence.
- `src/tray.rs` — Lightweight native Win32 system tray icon & context menu (`Shell_NotifyIconW` + `CreatePopupMenu` + `ShellExecuteW` Studio launcher).
- `src/esc.rs` — Double-`Esc` emergency pause listener.
- `src/capture.rs` — Win32 `BitBlt` capture, luma thumbnail diffing, and pure-Rust JPEG encoding.
- `src/ocr.rs` — Native Windows WinRT OCR (`windows::Media::Ocr`).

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
