# SkyEye v2.0.0

Fast, local, zero-API-key Windows desktop control daemon (**1.76 MB single native Rust `.exe`**) + MCP screen/audio perception server (`skyeye-sense`).

- **Zero Tkinter / zero C# / zero Python runtime required** for core desktop control.
- **Hardened localhost API** on `127.0.0.1:17777` (Bearer auth, loopback `Host` allowlist, `Origin`/`Sec-Fetch-Site` CSRF blocking).
- **Native Win32 + WinRT stack:** `CUIAutomation8` tree walks with generation-scoped refs, batched `SendInput` Unicode typing/clicks, `UpdateLayeredWindow` click-through orb (`WDA_EXCLUDEFROMCAPTURE`), double-`Esc` pause, `BitBlt` + JPEG `/frame`, and `windows::Media::Ocr`.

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
| Core binary size | Python + `.NET` + `FastUIA.exe` | **`1.76 MB`** | single `.exe` |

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

## Architecture
### Native Rust Core (`skyeye-rs/`)
- `src/main.rs` — Hardened `axum` HTTP/1.1 keep-alive server (`127.0.0.1:17777`), Bearer auth (`%LOCALAPPDATA%\SkyEye\token`), `/status`, `/windows`, `/ui`, `/frame`, `/ocr`, `/launch`, `/wait_change`, `/act`, `/say`, `/pause`, `/resume`, `/stop`.
- `src/uia.rs` — Dedicated COM MTA worker owning `CUIAutomation8` with `CacheRequest` batching, generation-scoped refs (`g{gen}:{id}`), and `diff=1` delta mode.
- `src/win32.rs` — DPI-aware window enumeration, UIPI elevation check, focus/close, virtual-screen mouse clicks, and chunked `SendInput` Unicode typing/hotkeys.
- `src/overlay.rs` — Click-through layered orb (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE`).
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
