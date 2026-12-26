"""Fast native Windows 11 WinRT OCR engine for zero-UIA apps, games, canvases & video frames.

- Zero VRAM, zero external binaries, zero disk I/O (BitBlt BGRA -> SoftwareBitmap in RAM).
- Cached OcrEngine singleton (~25-60ms per call after warm).
- Exact screen-coordinate bounding boxes {text, x, y, w, h, cx, cy}.
"""

from __future__ import annotations

import asyncio
import ctypes
import ctypes.wintypes as wt
import threading
import time
from typing import Any, Dict, List, Optional, Tuple

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32

try:
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
except Exception:
    pass

SRCCOPY = 0x00CC0020
CAPTUREBLT = 0x40000000
DIB_RGB_COLORS = 0


class _BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wt.DWORD),
        ("biWidth", wt.LONG),
        ("biHeight", wt.LONG),
        ("biPlanes", wt.WORD),
        ("biBitCount", wt.WORD),
        ("biCompression", wt.DWORD),
        ("biSizeImage", wt.DWORD),
        ("biXPelsPerMeter", wt.LONG),
        ("biYPelsPerMeter", wt.LONG),
        ("biClrUsed", wt.DWORD),
        ("biClrImportant", wt.DWORD),
    ]


class _BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", _BITMAPINFOHEADER), ("bmiColors", wt.DWORD * 3)]


def _find_window_rect(window_query: str = "") -> Tuple[int, str, Tuple[int, int, int, int]]:
    """Return (hwnd, title, (x, y, w, h)) for matching window or full primary screen."""
    sw = user32.GetSystemMetrics(0)
    sh = user32.GetSystemMetrics(1)
    if not window_query.strip():
        return 0, "FULL_SCREEN", (0, 0, sw, sh)

    q = window_query.strip().lower()
    matched: List[Tuple[int, str]] = []
    EnumProc = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)

    def _cb(hwnd, _lparam):
        if not user32.IsWindowVisible(hwnd):
            return True
        length = user32.GetWindowTextLengthW(hwnd)
        if length <= 0:
            return True
        buf = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, buf, length + 1)
        title = buf.value
        if q in title.lower():
            matched.append((int(hwnd), title))
        return True

    user32.EnumWindows(EnumProc(_cb), 0)
    if not matched:
        return 0, "NOT_FOUND", (0, 0, 0, 0)

    hwnd, title = matched[0]
    rect = wt.RECT()
    user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(rect))
    x1 = max(0, int(rect.left))
    y1 = max(0, int(rect.top))
    x2 = min(sw, int(rect.right))
    y2 = min(sh, int(rect.bottom))
    if x2 <= x1 or y2 <= y1:
        return hwnd, title, (0, 0, sw, sh)
    return hwnd, title, (x1, y1, x2 - x1, y2 - y1)


def _grab_bgra_region(x: int, y: int, w: int, h: int) -> bytes:
    """Zero-disk BitBlt capture returning top-down 32-bit BGRA bytes."""
    desktop_dc = user32.GetDC(0)
    mem_dc = gdi32.CreateCompatibleDC(desktop_dc)
    bmp = gdi32.CreateCompatibleBitmap(desktop_dc, w, h)
    old_bmp = gdi32.SelectObject(mem_dc, bmp)
    try:
        bmi = _BITMAPINFO()
        bmi.bmiHeader.biSize = ctypes.sizeof(_BITMAPINFOHEADER)
        bmi.bmiHeader.biWidth = w
        bmi.bmiHeader.biHeight = -h  # top-down DIB
        bmi.bmiHeader.biPlanes = 1
        bmi.bmiHeader.biBitCount = 32
        bmi.bmiHeader.biCompression = 0  # BI_RGB
        buf = ctypes.create_string_buffer(w * h * 4)
        gdi32.BitBlt(mem_dc, 0, 0, w, h, desktop_dc, x, y, SRCCOPY | CAPTUREBLT)
        gdi32.GetDIBits(mem_dc, bmp, 0, h, buf, ctypes.byref(bmi), DIB_RGB_COLORS)
        return buf.raw
    finally:
        gdi32.SelectObject(mem_dc, old_bmp)
        gdi32.DeleteObject(bmp)
        gdi32.DeleteDC(mem_dc)
        user32.ReleaseDC(0, desktop_dc)


_ENGINE = None
_ENGINE_LOCK = threading.Lock()


def _get_engine():
    global _ENGINE
    with _ENGINE_LOCK:
        if _ENGINE is not None:
            return _ENGINE
        from winrt.windows.media.ocr import OcrEngine
        eng = OcrEngine.try_create_from_user_profile_languages()
        if eng is None:
            from winrt.windows.globalization import Language
            eng = OcrEngine.try_create_from_language(Language("en-US"))
        if eng is None:
            raise RuntimeError("WinRT OcrEngine unavailable for current profile languages")
        _ENGINE = eng
        return _ENGINE


def _run_coro(coro):
    """Run an async WinRT operation safely whether or not an event loop is already running."""
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return asyncio.run(coro)

    holder: Dict[str, Any] = {}

    def _runner() -> None:
        try:
            holder["val"] = asyncio.run(coro)
        except Exception as e:
            holder["err"] = e

    t = threading.Thread(target=_runner, daemon=True)
    t.start()
    t.join(timeout=10.0)
    if "err" in holder:
        raise holder["err"]
    return holder.get("val")


async def _recognize_bgra(bgra: bytes, w: int, h: int, off_x: int, off_y: int) -> List[Dict[str, Any]]:
    from winrt.windows.graphics.imaging import BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap
    from winrt.windows.storage.streams import DataWriter

    eng = _get_engine()
    writer = DataWriter()
    writer.write_bytes(bgra)
    ibuf = writer.detach_buffer()
    bmp = SoftwareBitmap.create_copy_from_buffer(
        ibuf, BitmapPixelFormat.BGRA8, w, h, BitmapAlphaMode.PREMULTIPLIED
    )
    res = await eng.recognize_async(bmp)
    lines: List[Dict[str, Any]] = []
    for line in res.lines:
        words_out: List[Dict[str, Any]] = []
        min_x = min_y = 10**9
        max_x = max_y = -1
        for wd in line.words:
            r = wd.bounding_rect
            wx = int(round(r.x)) + off_x
            wy = int(round(r.y)) + off_y
            ww = max(1, int(round(r.width)))
            wh = max(1, int(round(r.height)))
            min_x = min(min_x, wx)
            min_y = min(min_y, wy)
            max_x = max(max_x, wx + ww)
            max_y = max(max_y, wy + wh)
            words_out.append({
                "text": wd.text,
                "x": wx, "y": wy, "w": ww, "h": wh,
                "cx": wx + ww // 2, "cy": wy + wh // 2,
            })
        if not words_out:
            continue
        lw = max(1, max_x - min_x)
        lh = max(1, max_y - min_y)
        lines.append({
            "text": line.text,
            "x": min_x, "y": min_y, "w": lw, "h": lh,
            "cx": min_x + lw // 2, "cy": min_y + lh // 2,
            "words": words_out,
        })
    return lines


def run_ocr(window: str = "", query: str = "") -> Dict[str, Any]:
    """Capture window/screen in RAM and return WinRT OCR lines/matches + screen coords + ocr_ms."""
    t0 = time.perf_counter()
    hwnd, title, (x, y, w, h) = _find_window_rect(window)
    if title == "NOT_FOUND" or w <= 0 or h <= 0:
        return {"ok": False, "error": f"window not found: {window!r}", "ocr_ms": round((time.perf_counter() - t0) * 1000.0, 1)}

    try:
        bgra = _grab_bgra_region(x, y, w, h)
        lines = _run_coro(_recognize_bgra(bgra, w, h, x, y)) or []
    except Exception as e:
        return {"ok": False, "error": f"winrt_ocr_error: {e}", "ocr_ms": round((time.perf_counter() - t0) * 1000.0, 1)}

    ocr_ms = round((time.perf_counter() - t0) * 1000.0, 1)
    q = query.strip().lower()
    if q:
        matches: List[Dict[str, Any]] = []
        # Check exact word matches first, then phrase matches on lines
        for ln in lines:
            for wd in ln["words"]:
                if q in wd["text"].lower():
                    matches.append({
                        "text": wd["text"],
                        "line": ln["text"],
                        "x": wd["x"], "y": wd["y"], "w": wd["w"], "h": wd["h"],
                        "cx": wd["cx"], "cy": wd["cy"],
                        "level": "word",
                    })
            if " " in q and q in ln["text"].lower():
                matches.append({
                    "text": ln["text"],
                    "x": ln["x"], "y": ln["y"], "w": ln["w"], "h": ln["h"],
                    "cx": ln["cx"], "cy": ln["cy"],
                    "level": "line",
                })
        return {
            "ok": True,
            "window": title,
            "hwnd": hwnd,
            "bounds": [x, y, w, h],
            "query": query,
            "matches": matches,
            "count": len(matches),
            "ocr_ms": ocr_ms,
        }

    # Compact output without redundant nested words unless needed
    compact_lines = [
        {"text": ln["text"], "x": ln["x"], "y": ln["y"], "w": ln["w"], "h": ln["h"], "cx": ln["cx"], "cy": ln["cy"]}
        for ln in lines
    ]
    return {
        "ok": True,
        "window": title,
        "hwnd": hwnd,
        "bounds": [x, y, w, h],
        "lines": compact_lines,
        "count": len(compact_lines),
        "ocr_ms": ocr_ms,
    }


def find_ocr_target(text: str, window: str = "") -> Optional[Dict[str, Any]]:
    """Return the best matching screen-coord target dict for `text`, or None."""
    res = run_ocr(window=window, query=text)
    if not res.get("ok"):
        return None
    matches = res.get("matches", [])
    if not matches:
        return None
    t_l = text.strip().lower()
    # Prefer exact case-insensitive match, then word-level match, then first match
    for m in matches:
        if m.get("text", "").strip().lower() == t_l:
            return {**m, "ocr_ms": res["ocr_ms"], "window": res["window"]}
    for m in matches:
        if m.get("level") == "word":
            return {**m, "ocr_ms": res["ocr_ms"], "window": res["window"]}
    return {**matches[0], "ocr_ms": res["ocr_ms"], "window": res["window"]}
