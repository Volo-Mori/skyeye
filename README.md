# SkyEye v1.0.0

Fast, local, zero-API-key Windows desktop control daemon + MCP screen/audio perception server (`skyeye-sense`).

## Benchmarks (Measured)
- **UI Tree Diff:** `2048 -> 60 chars` (`40` unchanged controls omitted on delta calls)
- **WinRT Local OCR:** `~93ms` warm (0 VRAM, screen-coordinate bounding boxes)
- **Pure-RAM 30 FPS Replay:** `~222ms` encode (`ddagrab` + `h264_nvenc` + WASAPI loopback audio, zero disk ring)

## Architecture
### Core (`SkyEye`)
- `daemon.py` — On-demand desktop control daemon on `http://127.0.0.1:17777` with Bearer auth (`%LOCALAPPDATA%\SkyEye\token`), loopback `Host` + CSRF origin blocking, double-`Esc` pause, and auto-stop.
- `FastUIA.cs` — Standalone C# `.NET UIAutomationClient` worker with `CacheRequest` batching, `IsPassword` tagging, and zero-mouse `InvokePattern` / `ValuePattern` / `SelectionItemPattern`. **Auto-compiles** via stock Windows `csc.exe` (`%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe`) into `FastUIA.exe` on first run (no Visual Studio or build tools needed).
- `uia_worker.ps1` — Legacy PowerShell UIA worker used automatically only as a fallback if `csc.exe` is unavailable.
- `uia_client.py` — Persistent pipe wrapper with strict timeouts and auto-respawn on hang/crash.
- `win32_io.py` — DPI-aware Win32 `BitBlt` capture, `SendInput` mouse/drag/scroll/Unicode typing, hotkeys, elevation detection, and global `Esc` listener.
- `overlay.py` — Click-through topmost floating orb/bubbles hidden from captures (`WDA_EXCLUDEFROMCAPTURE`).
- `sky.py` — Thin HTTP/1.1 Keep-Alive CLI client.

### Perception & MCP Server (`sense/`)
- `sense/mcp_server.py` — Stdio MCP server exposing `sense_*`, `watch_screen`, `watch_burst`, `act_and_watch`, `act_and_replay`, `grab_video_clip`, `delete_clip`, `sky_ocr`, `click_ocr`, and `sky_*` tools.
- `sense/capture.py` — Pure-RAM 30 FPS GPU replay ring (`ffmpeg ddagrab` -> `h264_nvenc`, fallback to `gdigrab` / `/frame`) + non-blocking WASAPI playback loopback via `PyAudioWPatch`. Optional lazy `faster-whisper` transcription.
- `sense/ocr.py` — Cached local Windows 10/11 WinRT OCR engine.
- `sense/skyeye_bridge.py` — Thread-safe HTTP/1.1 Keep-Alive bridge to `daemon.py`.

## Requirements
- Windows 10 or Windows 11 (x64)
- Python 3.10+
- **Optional (for `sense/` replay video):** `ffmpeg` / `ffprobe` on `PATH` (supports `ddagrab`/`gdigrab`; `h264_nvenc` used when an NVIDIA GPU is available).

## Installation

### Core Only
```powershell
pip install -r requirements.txt
```

### Core + `skyeye-sense` MCP Server
```powershell
pip install -r requirements-sense.txt
```

## Quick Start (CLI)
```powershell
python daemon.py                             # start daemon
python sky.py status                         # daemon status, screen size, UIA engine
python sky.py windows                        # list visible windows (with elevated flag)
python sky.py launch notepad                 # launch app detached
python sky.py focus "Notepad"                # instant Win32 focus/restore
python sky.py ui --window "Notepad" --max 60 # zero-screenshot UIA control tree
python sky.py run --stdin                    # batched JSON actions
python sky.py stop                           # shut down cleanly
```

## MCP Client Configuration
Add `skyeye-sense` to your MCP client config:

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

## Testing
```powershell
python tests/test_skyeye.py
python sense/test_sense.py
```

By default, tests that download `faster-whisper` models from Hugging Face are skipped so the suite runs offline-safe. Enable them with:

```powershell
$env:SKYEYE_ONLINE_TESTS = "1"
python sense/test_sense.py
```

## Safety
- **Loopback + Bearer auth + CSRF protection:** daemon binds to `127.0.0.1` and rejects cross-origin browser requests.
- **Double-`Esc`** pauses automation immediately from any app.
- **On-demand lifecycle:** zero idle CPU/GPU when stopped (`sense_stop` / `sky_stop`).

## License
[MIT](LICENSE) © 2026 Ashwin Garg
