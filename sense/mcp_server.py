"""skyeye-sense: Local stdio MCP server for Skydive-style screen + system-audio perception.

Wired directly into the SkyEye v1.0.0 daemon (no modifications to core files).
NO voice mode, NO microphone, NO TTS — Windows WASAPI playback loopback only.
"""

from __future__ import annotations

import json
import sys
import time
from pathlib import Path
from typing import Any, Dict, List

SENSE_DIR = Path(__file__).resolve().parent
if str(SENSE_DIR) not in sys.path:
    sys.path.insert(0, str(SENSE_DIR))

from mcp.server.mcpserver import Audio, Image, MCPServer  # noqa: E402

from capture import SenseCapture, _pcm_to_wav_bytes, delete_clip as _delete_clip  # noqa: E402
from ocr import find_ocr_target, run_ocr  # noqa: E402
from skyeye_bridge import SkyEyeBridge  # noqa: E402

mcp = MCPServer("skyeye-sense")
bridge = SkyEyeBridge()
capture = SenseCapture(skyeye_bridge=bridge)


@mcp.tool()
def sense_start(fps: int = 30, buffer_seconds: int = 30) -> str:
    """Start the 100% pure-RAM 30 FPS GPU ShadowPlay ring (ddagrab -> NVENC) + WASAPI loopback audio."""
    st = capture.start(fps=fps, buffer_seconds=buffer_seconds)
    return json.dumps(st, indent=2)


@mcp.tool()
def sense_stop() -> str:
    """Stop rolling capture immediately (0% idle CPU/GPU overhead)."""
    st = capture.stop()
    return json.dumps(st, indent=2)


@mcp.tool()
def sense_status() -> str:
    """Return rolling buffer state, audio device/RMS, and SkyEye v1.0.0 daemon status."""
    st = capture.status()
    st["skyeye"] = bridge.status()
    return json.dumps(st, indent=2)


def _ensure_frames(min_frames: int = 1, max_wait_s: float = 3.0) -> None:
    if not capture.is_running:
        capture.start()
    else:
        capture.touch()
    deadline = time.monotonic() + max(0.2, max_wait_s)
    while time.monotonic() < deadline:
        st = capture.status()
        if st["video_frames"] >= min_frames:
            return
        time.sleep(0.1)


@mcp.tool()
def watch_screen(
    seconds: float = 10.0,
    frames: int = 6,
    include_audio: bool = True,
    attach_audio_clip: bool = False,
    save_mp4: bool = False,
) -> list:
    """Return a timestamped contact sheet JPEG of recent screen activity + system-audio summary."""
    seconds = max(1.0, min(30.0, float(seconds)))
    frames = max(1, min(9, int(frames)))

    _ensure_frames(min_frames=1, max_wait_s=min(seconds, 3.0))
    # If buffer just started and has very few frames, allow a brief fill
    vframes = capture.get_recent_video(seconds, max_frames=frames)
    if len(vframes) < min(2, frames):
        time.sleep(min(0.6, seconds))
        vframes = capture.get_recent_video(seconds, max_frames=frames)

    if not vframes:
        # Final single-frame fallback via SkyEye /frame
        fres = bridge.frame(maxw=1280, quality=75)
        p = fres.get("path")
        if fres.get("ok") and p and Path(p).exists():
            now_m, now_w = time.monotonic(), time.time()
            vframes = [(now_m, now_w, Path(p).read_bytes(), "")]

    if not vframes:
        return [json.dumps({"ok": False, "error": "no video frames available"})]

    sheet_jpeg, timeline = capture.build_contact_sheet(vframes, target_count=frames)

    summary: Dict[str, Any] = {
        "ok": True,
        "window_seconds": seconds,
        "video_frames_buffered": len(vframes),
        "video_backend": capture.status().get("video_backend"),
        "timeline": timeline,
    }

    pcm = None
    wav_bytes = None
    if include_audio or attach_audio_clip or save_mp4:
        pcm, _ = capture.get_recent_audio(seconds)
    if include_audio and pcm is not None:
        summary["audio"] = capture.analyze_audio(pcm, run_stt=True)
        summary["audio_device"] = capture.status().get("audio_device")
    if save_mp4 and pcm is not None:
        try:
            summary["saved_mp4"] = capture.export_mp4(vframes, pcm)
        except Exception as e:
            summary["saved_mp4_error"] = str(e)
    if attach_audio_clip and pcm is not None and pcm.size > 0:
        wav_bytes = _pcm_to_wav_bytes(pcm)

    out: list = [
        Image(data=sheet_jpeg, format="jpeg"),
        json.dumps(summary, indent=2),
    ]
    if wav_bytes:
        out.append(Audio(data=wav_bytes, format="wav"))
    return out


@mcp.tool()
def act_and_watch(
    steps: List[Dict[str, Any]],
    settle_seconds: float = 2.0,
    frames: int = 4,
    include_audio: bool = True,
) -> list:
    """Run a SkyEye v1.0.0 /act batch, watch the next settle_seconds, and return contact sheet + summary."""
    settle_seconds = max(0.3, min(10.0, float(settle_seconds)))
    frames = max(1, min(9, int(frames)))

    _ensure_frames(min_frames=1, max_wait_s=2.0)
    t_before = time.monotonic()
    act_res = bridge.act(steps, diff=False)
    time.sleep(settle_seconds)
    elapsed = max(1.0, time.monotonic() - t_before + 0.5)

    vframes = capture.get_recent_video(elapsed)
    if not vframes:
        return [json.dumps({"ok": False, "action": act_res, "error": "no video frames captured"})]

    sheet_jpeg, timeline = capture.build_contact_sheet(vframes, target_count=frames)
    summary: Dict[str, Any] = {
        "ok": bool(act_res.get("ok", False)),
        "action": act_res,
        "timeline": timeline,
        "video_backend": capture.status().get("video_backend"),
    }
    if include_audio:
        pcm, _ = capture.get_recent_audio(elapsed)
        summary["audio"] = capture.analyze_audio(pcm, run_stt=True)

    return [
        Image(data=sheet_jpeg, format="jpeg"),
        json.dumps(summary, indent=2),
    ]


@mcp.tool()
def watch_burst(seconds: float = 2.0, frames: int = 9) -> list:
    """Fast zero-disk contact sheet of brief animations/flashes over the last 1-5 seconds."""
    seconds = max(0.5, min(5.0, float(seconds)))
    frames = max(2, min(9, int(frames)))
    return watch_screen(seconds=seconds, frames=frames, include_audio=False, attach_audio_clip=False, save_mp4=False)


@mcp.tool()
def act_and_replay(
    steps: List[Dict[str, Any]],
    settle_seconds: float = 1.0,
    return_mp4: bool = False,
    include_ui: bool = True,
    include_audio: bool = True,
    diff_only: bool = False,
) -> list:
    """Turbo single-trip: run SkyEye /act, wait settle_seconds, return action + UI tree (or diff) + instant replay + audio."""
    settle_seconds = max(0.0, min(10.0, float(settle_seconds)))
    _ensure_frames(min_frames=1, max_wait_s=2.5)
    t_before = time.monotonic()
    act_res = bridge.act(steps, diff=False)
    if settle_seconds > 0:
        time.sleep(settle_seconds)
    elapsed = max(1.0, time.monotonic() - t_before + 1.0)

    payload: Dict[str, Any] = {
        "ok": bool(act_res.get("ok", False)),
        "action": act_res,
        "video_backend": capture.status().get("video_backend"),
    }
    if include_ui:
        payload["ui_tree"] = bridge.ui(max_nodes=60, diff_only=diff_only)
    if include_audio:
        pcm, _ = capture.get_recent_audio(elapsed)
        payload["audio"] = capture.analyze_audio(pcm, run_stt=True)

    if return_mp4:
        payload["replay"] = capture.grab_video_clip(
            seconds=min(30.0, max(2.0, elapsed)),
            include_audio=include_audio,
            mode="replay",
        )
        return [json.dumps(payload, indent=2)]

    vframes = capture.get_recent_video(elapsed, max_frames=4)
    if not vframes:
        payload["replay"] = {"ok": False, "error": "no video frames captured"}
        return [json.dumps(payload, indent=2)]
    sheet_jpeg, timeline = capture.build_contact_sheet(vframes, target_count=4)
    payload["replay"] = {"ok": True, "mode": "contact_sheet", "timeline": timeline}
    return [
        Image(data=sheet_jpeg, format="jpeg"),
        json.dumps(payload, indent=2),
    ]


@mcp.tool()
def grab_video_clip(
    seconds: float = 10.0,
    fps: int = 30,
    max_width: int = 960,
    include_audio: bool = True,
    mode: str = "replay",
) -> str:
    """Grab an instant ShadowPlay replay MP4 (mode='replay', piped from pure-RAM GOP ring in ~100-150ms)
    or record forward (mode='live'). Always reuses active WASAPI loopback buffer when sense is running.

    Always call delete_clip(path) immediately after read_file finishes so zero temp files remain.
    """
    res = capture.grab_video_clip(seconds=seconds, fps=fps, max_width=max_width, include_audio=include_audio, mode=mode)
    return json.dumps(res, indent=2)


@mcp.tool()
def sky_ocr(window: str = "", query: str = "") -> str:
    """Run fast local Windows 11 WinRT OCR (0 VRAM, ~25-60ms) on a window or full screen.

    Returns exact screen-coordinate bounding boxes {text, x, y, w, h, cx, cy} plus ocr_ms.
    Ideal for games, canvases, video players, and zero-UIA apps.
    """
    return json.dumps(run_ocr(window=window, query=query), indent=2)


@mcp.tool()
def click_ocr(text: str, window: str = "", button: str = "left", double: bool = False) -> str:
    """Locate on-screen `text` via local WinRT OCR and click (cx, cy) via SkyEye v1.0.0 Keep-Alive in one call."""
    target = find_ocr_target(text=text, window=window)
    if not target:
        return json.dumps({"ok": False, "error": f"ocr text not found: {text!r}", "window": window}, indent=2)
    op = "double_click" if double else "click"
    act_res = bridge.act([{"op": op, "x": target["cx"], "y": target["cy"], "button": button}], diff=False)
    return json.dumps({"ok": bool(act_res.get("ok", False)), "target": target, "action": act_res}, indent=2)


@mcp.tool()
def delete_clip(path: str) -> str:
    """Delete a captured clip strictly inside %TEMP%\\skyeye_sense\\."""
    return json.dumps(_delete_clip(path), indent=2)


@mcp.tool()
def sky_launch(app: str, args: List[str] | None = None, background: bool = False) -> str:
    """Launch an app detached via SkyEye v1.0.0 (aliases: chrome, brave, notepad, calc, explorer, etc.)."""
    return json.dumps(bridge.launch(app, args=args, background=background), indent=2)


@mcp.tool()
def sky_focus(title: str) -> str:
    """Focus/restore a window by title substring via SkyEye v1.0.0 Keep-Alive."""
    return json.dumps(bridge.focus(title), indent=2)


@mcp.tool()
def sky_close(title: str) -> str:
    """Cleanly close a window (WM_CLOSE) by title substring via SkyEye v1.0.0 Keep-Alive."""
    return json.dumps(bridge.close_window(title), indent=2)


@mcp.tool()
def sky_stop() -> str:
    """Shut down the SkyEye v1.0.0 daemon cleanly."""
    return json.dumps(bridge.stop_daemon(), indent=2)


@mcp.tool()
def sky_windows() -> str:
    """List visible top-level windows via SkyEye v1.0.0 (includes UIPI elevated flag)."""
    return json.dumps(bridge.windows(), indent=2)


@mcp.tool()
def sky_ui(max_nodes: int = 60, window: str = "", diff_only: bool = False) -> str:
    """Dump compact UIA control tree (or delta when diff_only=True) of the active/named window via SkyEye v1.0.0."""
    res = bridge.ui(max_nodes=max_nodes, window=window, diff_only=diff_only)
    if res.get("ok") and "text" in res:
        return str(res["text"])
    return json.dumps(res, indent=2)


@mcp.tool()
def sky_act(steps: List[Dict[str, Any]], diff: bool = False) -> str:
    """Execute a fast SkyEye v1.0.0 /act batch (no extra screenshot wait when diff=False)."""
    return json.dumps(bridge.act(steps, diff=diff), indent=2)


if __name__ == "__main__":
    mcp.run(transport="stdio")
