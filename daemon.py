"""SkyEye — Zero-API-key live screen watcher & Skydive-style desktop control daemon.

Listens on http://127.0.0.1:17777
Endpoints:
  GET  /status          Current state, FPS, frame seq, screen size, diff info
  GET  /frame           Saves latest frame (or ?grid=1, ?diff=1, ?maxw=1280) and returns metadata + path
  POST /act             Execute batched desktop actions with mouse-override & Esc×2 safety
  POST /highlight       Draw a highlight box or ring directly on the desktop overlay
  POST /wait_change     Wait until the screen changes past a threshold (or timeout)
  POST /pause           Pause control manually
  POST /resume          Resume control
  POST /stop            Shut down daemon cleanly
"""

from __future__ import annotations

import hmac
import json
import os
import secrets
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple
from urllib.parse import parse_qs, urlparse

import cv2
import numpy as np

from overlay import SkydiveOverlay
from uia_client import UIAClient
import win32_io as wio

HOST = "127.0.0.1"
PORT = 17777
FRAME_DIR = Path(__file__).parent / ".frames"
FRAME_DIR.mkdir(exist_ok=True)

TOKEN_DIR = Path(os.environ.get("LOCALAPPDATA", str(Path.home()))) / "SkyEye"
TOKEN_FILE = TOKEN_DIR / "token"
AUTH_TOKEN = ""


def _init_auth_token() -> str:
    global AUTH_TOKEN
    TOKEN_DIR.mkdir(parents=True, exist_ok=True)
    AUTH_TOKEN = secrets.token_urlsafe(32)
    TOKEN_FILE.write_text(AUTH_TOKEN, encoding="utf-8")
    return AUTH_TOKEN

SW_SHOWNORMAL = 1
SW_SHOWNOACTIVATE = 4
SW_RESTORE = 9
WM_CLOSE = 0x0010


def _is_window_responsive(hwnd: int, timeout_ms: int = 150) -> bool:
    """Hung-window pre-flight (IsHungAppWindow + SendMessageTimeoutW WM_NULL)."""
    try:
        u32 = wio.user32
        if u32.IsHungAppWindow(hwnd):
            return False
        WM_NULL = 0x0000
        SMTO_ABORTIFHUNG = 0x0002
        result = wio.ctypes.c_size_t(0)
        ok = u32.SendMessageTimeoutW(
            hwnd, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, timeout_ms, wio.ctypes.byref(result)
        )
        return bool(ok)
    except Exception:
        return True


def _focus_hwnd(hwnd: int) -> bool:
    """Deterministic focus via AttachThreadInput + BringWindowToTop with hung-window guard."""
    try:
        if not _is_window_responsive(hwnd, timeout_ms=150):
            return False
        u32 = wio.user32
        k32 = wio.ctypes.windll.kernel32
        if u32.IsIconic(hwnd):
            u32.ShowWindow(hwnd, SW_RESTORE)
        fg = u32.GetForegroundWindow()
        cur_tid = k32.GetCurrentThreadId()
        fg_tid = u32.GetWindowThreadProcessId(fg, None) if fg else 0
        attached = False
        if fg_tid and fg_tid != cur_tid and (fg == hwnd or _is_window_responsive(fg, timeout_ms=100)):
            attached = bool(u32.AttachThreadInput(cur_tid, fg_tid, True))
        try:
            u32.BringWindowToTop(hwnd)
            u32.SetForegroundWindow(hwnd)
        finally:
            if attached:
                u32.AttachThreadInput(cur_tid, fg_tid, False)
        return True
    except Exception:
        return False


def _close_hwnd(hwnd: int) -> bool:
    try:
        wio.user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
        return True
    except Exception:
        return False


def _top_visible_non_self_hwnd() -> int:
    """Return foreground hwnd unless it belongs to this daemon (e.g. tk overlay); else walk Z-order."""
    u32 = wio.user32
    my_pid = os.getpid()
    GW_HWNDNEXT = 2
    GWL_EXSTYLE = -20
    WS_EX_TOOLWINDOW = 0x00000080

    def _hwnd_pid(h: int) -> int:
        pid = wio.ctypes.wintypes.DWORD(0)
        u32.GetWindowThreadProcessId(wio.ctypes.wintypes.HWND(h), wio.ctypes.byref(pid))
        return int(pid.value)

    fg = int(u32.GetForegroundWindow() or 0)
    if fg and _hwnd_pid(fg) != my_pid:
        return fg

    # Walk Z-order from topmost window to find first visible titled non-SkyEye app window
    hwnd = int(u32.GetTopWindow(0) or 0)
    seen = 0
    while hwnd and seen < 256:
        seen += 1
        try:
            if u32.IsWindowVisible(hwnd) and _hwnd_pid(hwnd) != my_pid:
                ex_style = int(u32.GetWindowLongW(hwnd, GWL_EXSTYLE))
                if not (ex_style & WS_EX_TOOLWINDOW):
                    tlen = int(u32.GetWindowTextLengthW(hwnd))
                    if tlen > 0:
                        return hwnd
        except Exception:
            pass
        hwnd = int(u32.GetWindow(hwnd, GW_HWNDNEXT) or 0)
    return 0

APP_ALIASES = {
    "chrome": r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    "brave": os.path.expandvars(r"%LOCALAPPDATA%\BraveSoftware\Brave-Browser\Application\brave.exe"),
    "explorer": "explorer.exe",
    "notepad": "notepad.exe",
    "calc": "calc.exe",
    "calculator": "calc.exe",
    "cmd": "cmd.exe",
    "powershell": "powershell.exe",
}


def _launch_app(target: str, args: Optional[List[str]] = None, background: bool = True) -> Dict[str, Any]:
    """Launch app detached so it ALWAYS survives SkyEye stopping (never killed with daemon tree)."""
    exe = APP_ALIASES.get(target.strip().lower(), target)
    arg_list = [str(a) for a in (args or [])]
    cmd = [exe] + arg_list
    si = subprocess.STARTUPINFO()
    si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    si.wShowWindow = SW_SHOWNOACTIVATE if background else SW_SHOWNORMAL
    t0 = time.monotonic()
    flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP | 0x01000000  # CREATE_BREAKAWAY_FROM_JOB
    try:
        proc = subprocess.Popen(cmd, startupinfo=si, creationflags=flags, close_fds=True)
        return {
            "ok": True,
            "pid": proc.pid,
            "path": exe,
            "args": arg_list,
            "background": background,
            "detached": True,
            "launch_ms": round((time.monotonic() - t0) * 1000, 1),
        }
    except Exception:
        # Fallback: launch via Win32 ShellExecuteW so Explorer/shell owns it outside daemon's job
        try:
            params = subprocess.list2cmdline(arg_list) if arg_list else None
            rc = wio.ctypes.windll.shell32.ShellExecuteW(
                None, "open", exe, params, None,
                SW_SHOWNOACTIVATE if background else SW_SHOWNORMAL,
            )
            if rc > 32:
                return {
                    "ok": True,
                    "pid": 0,
                    "path": exe,
                    "args": arg_list,
                    "background": background,
                    "detached": True,
                    "method": "ShellExecuteW",
                    "launch_ms": round((time.monotonic() - t0) * 1000, 1),
                }
            return {"ok": False, "error": f"ShellExecuteW failed (code {rc}) for {exe!r}"}
        except Exception as e:
            return {"ok": False, "error": f"launch failed for {exe!r}: {e}"}


def _compute_diff(prev_small: np.ndarray, curr_small: np.ndarray, scale_x: float, scale_y: float) -> Tuple[float, Optional[List[int]]]:
    """Return (percent_changed_0_to_100, bounding_box_[x,y,w,h]_or_None)."""
    diff = cv2.absdiff(prev_small, curr_small)
    gray = cv2.cvtColor(diff, cv2.COLOR_BGR2GRAY)
    _, mask = cv2.threshold(gray, 18, 255, cv2.THRESH_BINARY)
    changed_px = int(cv2.countNonZero(mask))
    total_px = mask.shape[0] * mask.shape[1]
    pct = round((changed_px / max(1, total_px)) * 100.0, 3)
    if pct < 0.05:
        return pct, None
    x, y, w, h = cv2.boundingRect(mask)
    return pct, [int(x * scale_x), int(y * scale_y), int(w * scale_x), int(h * scale_y)]


def _draw_grid(img: np.ndarray, step: int = 200) -> np.ndarray:
    """Draw subtle coordinate gridlines + crisp pixel labels for accurate first-try clicks."""
    out = img.copy()
    h, w = out.shape[:2]
    for x in range(0, w, step):
        cv2.line(out, (x, 0), (x, h), (0, 229, 255), 1, cv2.LINE_AA)
        cv2.rectangle(out, (x + 2, 2), (x + 56, 20), (15, 22, 32), -1)
        cv2.putText(out, str(x), (x + 5, 16), cv2.FONT_HERSHEY_SIMPLEX, 0.45, (0, 229, 255), 1, cv2.LINE_AA)
    for y in range(0, h, step):
        cv2.line(out, (0, y), (w, y), (0, 229, 255), 1, cv2.LINE_AA)
        if y > 0:
            cv2.rectangle(out, (2, y + 2), (56, y + 20), (15, 22, 32), -1)
            cv2.putText(out, str(y), (5, y + 16), cv2.FONT_HERSHEY_SIMPLEX, 0.45, (0, 229, 255), 1, cv2.LINE_AA)
    # Draw cursor marker
    cx, cy = wio.get_cursor_pos()
    if 0 <= cx < w and 0 <= cy < h:
        cv2.circle(out, (cx, cy), 10, (0, 100, 255), 2, cv2.LINE_AA)
        cv2.circle(out, (cx, cy), 3, (255, 255, 255), -1, cv2.LINE_AA)
    return out


class SkyEyeEngine:
    def __init__(self, fps: float = 5.0, use_overlay: bool = True):
        self.target_fps = fps
        self.overlay = SkydiveOverlay(
            enabled=use_overlay,
            on_pause_toggle=self.toggle_pause,
            on_stop=self._request_shutdown,
        )
        self.uia = UIAClient()
        self.lock = threading.Lock()
        self.running = True
        self.paused = False
        self.pause_reason = ""
        self.acting = False
        self.last_esc_time = 0.0
        self.esc_was_down = False

        self.frame_seq = 0
        self.last_frame_ts = 0.0
        self.latest_bgr: Optional[np.ndarray] = None
        self.latest_small: Optional[np.ndarray] = None
        self.last_diff_pct = 0.0
        self.last_diff_bbox: Optional[List[int]] = None
        self.last_change_ts = 0.0
        _, _, sw, sh = wio.screen_rect()
        self.screen_w = sw
        self.screen_h = sh
        self.measured_fps = 0.0
        self.win_event = threading.Event()
        self.last_win_event_ts = time.monotonic()
        self._cap_lock = threading.Lock()
        self._capturer: Optional[wio.ScreenCapturer] = None

        self._safety_thread = threading.Thread(target=self._safety_loop, daemon=True)
        self._hook_thread = threading.Thread(target=self._winevent_loop, daemon=True)

    def start(self) -> None:
        self.overlay.start()
        self.overlay.set_status("watching")
        self._safety_thread.start()
        self._hook_thread.start()
        threading.Thread(target=self._warm_uia, daemon=True).start()

    def _winevent_loop(self) -> None:
        """Win32 SetWinEventHook message pump — wakes wait_window in <5 ms on window/title changes."""
        import ctypes
        import ctypes.wintypes as wt

        EVENT_SYSTEM_FOREGROUND = 0x0003
        EVENT_OBJECT_NAMECHANGE = 0x800C
        WINEVENT_OUTOFCONTEXT = 0x0000
        WinEventProcType = ctypes.WINFUNCTYPE(
            None, wt.HANDLE, wt.DWORD, wt.HWND, wt.LONG, wt.LONG, wt.DWORD, wt.DWORD
        )

        def _cb(_hook, _event, _hwnd, _id_obj, _id_child, _thread, _time):
            self.last_win_event_ts = time.monotonic()
            self.win_event.set()

        cb = WinEventProcType(_cb)
        u32 = ctypes.windll.user32
        h1 = u32.SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0, cb, 0, 0, WINEVENT_OUTOFCONTEXT)
        h2 = u32.SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, 0, cb, 0, 0, WINEVENT_OUTOFCONTEXT)
        msg = wt.MSG()
        try:
            while self.running:
                if u32.PeekMessageW(ctypes.byref(msg), 0, 0, 0, 1):
                    u32.TranslateMessage(ctypes.byref(msg))
                    u32.DispatchMessageW(ctypes.byref(msg))
                else:
                    time.sleep(0.01)
        finally:
            if h1:
                u32.UnhookWinEvent(h1)
            if h2:
                u32.UnhookWinEvent(h2)

    def _warm_uia(self) -> None:
        try:
            self.uia.start()
        except Exception:
            pass

    def stop(self) -> None:
        self.running = False
        self.uia.stop()
        with self._cap_lock:
            if self._capturer is not None:
                try:
                    self._capturer.close()
                except Exception:
                    pass
                self._capturer = None
        self.overlay.set_status("stopped", "SKYEYE  •  STOPPED")
        time.sleep(0.15)
        self.overlay.stop()

    def pause(self, reason: str = "manual") -> None:
        with self.lock:
            self.paused = True
            self.pause_reason = reason
        self.overlay.set_status("paused", f"SKYEYE  •  PAUSED ({reason})")

    def resume(self) -> None:
        with self.lock:
            self.paused = False
            self.pause_reason = ""
        self.overlay.set_status("watching", f"SKYEYE  •  {self.measured_fps:.1f} FPS  •  WATCHING")

    def toggle_pause(self) -> None:
        if self.paused:
            self.resume()
            self.overlay.say("Resumed, sir.", state="watching")
        else:
            self.pause("button")
            self.overlay.say("Paused. Standing by.", state="paused")

    def say(self, text: str, state: str = "speaking", chime: bool = False) -> None:
        self.overlay.say(text, state=state, chime=chime)

    def diagram(self, title: str, steps: List[str], duration: float = 7.0) -> None:
        self.overlay.diagram(title, steps, duration=duration)

    def _request_shutdown(self) -> None:
        def _die() -> None:
            time.sleep(0.1)
            self.stop()
            if SERVER:
                SERVER.shutdown()
        threading.Thread(target=_die, daemon=True).start()

    def _safety_loop(self) -> None:
        """Listen globally for double-Esc emergency stop (works from any app)."""
        while self.running:
            down = wio.is_esc_pressed()
            if down and not self.esc_was_down:
                now = time.monotonic()
                if now - self.last_esc_time <= 0.6:
                    self.pause("Esc×2")
                    self.last_esc_time = 0.0
                else:
                    self.last_esc_time = now
            self.esc_was_down = down
            time.sleep(0.02)

    def _capture_on_demand(self, need_bgr: bool = False) -> Tuple[Optional[np.ndarray], np.ndarray, int, int]:
        """On-demand BitBlt capture (zero idle CPU churn when no diff/frame is requested)."""
        with self._cap_lock:
            if self._capturer is None:
                self._capturer = wio.ScreenCapturer(primary_only=True)
            bgr = self._capturer.grab_bgr()
        h, w = bgr.shape[:2]
        small_w, small_h = 320, max(1, int(320 * (h / max(1, w))))
        small = cv2.resize(bgr, (small_w, small_h), interpolation=cv2.INTER_AREA)
        self.screen_w, self.screen_h = w, h
        self.frame_seq += 1
        self.last_frame_ts = time.time()
        self.latest_small = small
        if need_bgr:
            self.latest_bgr = bgr
            return bgr, small, w, h
        return None, small, w, h

    def status(self) -> Dict[str, Any]:
        # Pure in-memory metadata: zero GDI calls, zero capture-thread lock contention (<5ms)
        return {
            "ok": True,
            "paused": self.paused,
            "pause_reason": self.pause_reason,
            "acting": self.acting,
            "fps": 0.0,
            "capture_mode": "on_demand",
            "frame_seq": self.frame_seq,
            "screen": [self.screen_w, self.screen_h],
            "cursor": list(wio.get_cursor_pos()),
            "uia_engine": self.uia.engine,
            "last_diff_pct": self.last_diff_pct,
            "last_diff_bbox": self.last_diff_bbox,
            "last_change_age_s": round(time.time() - self.last_change_ts, 2) if self.last_change_ts else None,
        }

    def save_frame(
        self,
        grid: bool = False,
        crop_bbox: Optional[List[int]] = None,
        max_width: int = 1280,
        quality: int = 80,
        name: str = "latest.jpg",
    ) -> Dict[str, Any]:
        img, _, orig_w, orig_h = self._capture_on_demand(need_bgr=True)
        assert img is not None
        seq = self.frame_seq
        diff_pct = self.last_diff_pct
        diff_bbox = self.last_diff_bbox

        if grid:
            img = _draw_grid(img, step=200)

        used_bbox = None
        if crop_bbox and len(crop_bbox) == 4:
            x, y, w, h = crop_bbox
            pad = 24
            x1 = max(0, x - pad)
            y1 = max(0, y - pad)
            x2 = min(orig_w, x + w + pad)
            y2 = min(orig_h, y + h + pad)
            if x2 > x1 and y2 > y1:
                img = img[y1:y2, x1:x2]
                used_bbox = [x1, y1, x2 - x1, y2 - y1]

        scale = 1.0
        if max_width > 0 and img.shape[1] > max_width:
            scale = max_width / img.shape[1]
            img = cv2.resize(img, (max_width, int(img.shape[0] * scale)), interpolation=cv2.INTER_AREA)

        out_path = FRAME_DIR / name
        cv2.imwrite(str(out_path), img, [cv2.IMWRITE_JPEG_QUALITY, max(40, min(95, quality))])
        return {
            "ok": True,
            "path": str(out_path),
            "frame_seq": seq,
            "screen": [orig_w, orig_h],
            "saved_size": [img.shape[1], img.shape[0]],
            "scale": round(scale, 4),
            "crop_bbox": used_bbox,
            "last_diff_pct": diff_pct,
            "last_diff_bbox": diff_bbox,
            "cursor": list(wio.get_cursor_pos()),
        }

    def wait_for_change(self, timeout_s: float = 3.0, min_pct: float = 0.25) -> Dict[str, Any]:
        _, baseline, w, h = self._capture_on_demand(need_bgr=False)
        sw, sh = baseline.shape[1], baseline.shape[0]
        start = time.monotonic()
        while time.monotonic() - start < timeout_s:
            time.sleep(0.05)
            _, curr, _, _ = self._capture_on_demand(need_bgr=False)
            if curr.shape == baseline.shape:
                pct, bbox = _compute_diff(baseline, curr, w / sw, h / sh)
                if pct >= min_pct:
                    self.last_diff_pct = pct
                    self.last_diff_bbox = bbox
                    self.last_change_ts = time.time()
                    return {
                        "ok": True,
                        "changed": True,
                        "elapsed_s": round(time.monotonic() - start, 3),
                        "diff_pct": pct,
                        "diff_bbox": bbox,
                    }
        return {"ok": True, "changed": False, "elapsed_s": round(timeout_s, 3), "diff_pct": 0.0, "diff_bbox": None}

    def run_actions(
        self,
        actions: List[Dict[str, Any]],
        capture_after: bool = False,
        grid: bool = False,
        restore_cursor: bool = False,
        default_window: str = "",
        default_hwnd: int = 0,
        want_diff: bool = False,
        settle_ms: float = 80.0,
    ) -> Dict[str, Any]:
        with self.lock:
            if self.paused:
                return {"ok": False, "paused": True, "reason": self.pause_reason, "executed": 0}
            self.acting = True
        baseline = None
        w, h = self.screen_w, self.screen_h
        if want_diff or capture_after:
            _, baseline, w, h = self._capture_on_demand(need_bgr=False)

        executed = 0
        results = []
        t_batch_start = time.monotonic()
        orig_cursor = wio.get_cursor_pos()
        last_agent_pos = orig_cursor

        try:
            for idx, act in enumerate(actions):
                if self.paused:
                    results.append({"index": idx, "aborted": True, "reason": self.pause_reason})
                    break

                # Human mouse override check (skip when restore_cursor is on or on first step)
                if idx > 0 and not restore_cursor:
                    cur = wio.get_cursor_pos()
                    dist = ((cur[0] - last_agent_pos[0]) ** 2 + (cur[1] - last_agent_pos[1]) ** 2) ** 0.5
                    if dist > 45:
                        self.pause("mouse moved")
                        results.append({"index": idx, "aborted": True, "reason": "mouse moved"})
                        break

                t_step = time.monotonic()
                op = str(act.get("op", "")).lower()
                act_win = str(act.get("window", default_window))
                act_hwnd = int(act.get("hwnd", default_hwnd))
                self.overlay.set_status("acting", f"SKYEYE  •  {op} ({idx + 1}/{len(actions)})")

                if op == "launch":
                    r = _launch_app(
                        str(act.get("path", act.get("app", ""))),
                        args=act.get("args"),
                        background=bool(act.get("background", True)),
                    )
                    results.append({"index": idx, "op": op, **r})
                    if not r.get("ok"):
                        break
                elif op == "ensure_window":
                    # Focus existing window if open; otherwise launch app once (no duplicates!)
                    title = str(act.get("title", act_win))
                    matched = None
                    wl = self.uia.windows()
                    for winfo in wl.get("windows", []):
                        if title.lower() in winfo.get("title", "").lower():
                            matched = winfo
                            break
                    if matched:
                        ok = _focus_hwnd(int(matched["hwnd"]))
                        results.append({"index": idx, "op": op, "ok": ok, "reused": True, "window": matched})
                    else:
                        r = _launch_app(
                            str(act.get("app", act.get("path", ""))),
                            args=act.get("args"),
                            background=bool(act.get("background", False)),
                        )
                        results.append({"index": idx, "op": op, "reused": False, **r})
                        if not r.get("ok"):
                            break
                elif op in ("focus_window", "close_window"):
                    target_hwnd = act_hwnd
                    matched_title = ""
                    if not target_hwnd and act_win:
                        wl = self.uia.windows()
                        for winfo in wl.get("windows", []):
                            if act_win.lower() in winfo.get("title", "").lower():
                                target_hwnd = int(winfo["hwnd"])
                                matched_title = winfo["title"]
                                break
                    if not target_hwnd:
                        results.append({"index": idx, "op": op, "ok": False, "error": f"window not found: {act_win}"})
                        break
                    ok = _focus_hwnd(target_hwnd) if op == "focus_window" else _close_hwnd(target_hwnd)
                    results.append({"index": idx, "op": op, "ok": ok, "hwnd": target_hwnd, "title": matched_title})
                elif op in ("click", "double_click", "right_click"):
                    # UIPI pre-flight: fail fast if non-elevated SkyEye targets an elevated window
                    if not wio.SELF_ELEVATED:
                        chk_hwnd = act_hwnd or wio.user32.GetForegroundWindow()
                        if chk_hwnd and wio.is_window_elevated(chk_hwnd):
                            results.append({"index": idx, "op": op, "ok": False, "error": "elevated_target", "hwnd": int(chk_hwnd)})
                            return {
                                "ok": False, "error": "elevated_target", "hwnd": int(chk_hwnd),
                                "executed": executed, "total_ms": round((time.monotonic() - t_batch_start) * 1000, 1),
                                "results": results,
                            }
                    x, y = int(act["x"]), int(act["y"])
                    btn = "right" if op == "right_click" else act.get("button", "left")
                    clicks = 2 if op == "double_click" else int(act.get("clicks", 1))
                    label = act.get("label", f"{op} {x},{y}")
                    self.overlay.show_ring(x, y, label=label, color="#00E5FF", duration=0.55)
                    wio.mouse_click(x, y, button=btn, clicks=clicks)
                    if restore_cursor:
                        wio.mouse_move(orig_cursor[0], orig_cursor[1])
                    else:
                        last_agent_pos = (x, y)
                    results.append({"index": idx, "op": op, "x": x, "y": y})
                elif op == "click_text":
                    name = str(act["name"])
                    exact = bool(act.get("exact", False))
                    elem_type = str(act.get("type", act.get("role", "")))
                    retries = int(act.get("retries", 20))
                    found = None
                    for _ in range(max(1, retries)):
                        r = self.uia.find(name, exact=exact, hwnd=act_hwnd, window=act_win, elem_type=elem_type)
                        if r.get("ok") and r.get("match"):
                            found = r["match"]
                            break
                        time.sleep(0.015)
                    if not found:
                        results.append({"index": idx, "op": op, "ok": False, "error": f"not found: {name}"})
                        break
                    x, y = int(found["x"]), int(found["y"])
                    btn = str(act.get("button", "left"))
                    clicks = int(act.get("clicks", 1))
                    self.overlay.show_ring(x, y, label=found["name"], color="#22C55E", duration=0.55)
                    wio.mouse_click(x, y, button=btn, clicks=clicks)
                    if restore_cursor:
                        wio.mouse_move(orig_cursor[0], orig_cursor[1])
                    else:
                        last_agent_pos = (x, y)
                    results.append({"index": idx, "op": op, "ok": True, "name": found["name"], "x": x, "y": y})
                elif op == "invoke_text":
                    # True zero-mouse click via UIA InvokePattern/Expand/Select, fallback to SendInput
                    name = str(act["name"])
                    exact = bool(act.get("exact", False))
                    elem_type = str(act.get("type", act.get("role", "")))
                    retries = int(act.get("retries", 25))
                    res = None
                    for _ in range(max(1, retries)):
                        r = self.uia.invoke(name, exact=exact, hwnd=act_hwnd, window=act_win, elem_type=elem_type)
                        if r.get("found"):
                            res = r
                            break
                        time.sleep(0.015)
                    if not res:
                        results.append({"index": idx, "op": op, "ok": False, "error": f"not found: {name}"})
                        break
                    x, y = int(res["x"]), int(res["y"])
                    self.overlay.show_ring(x, y, label=f"{res['name']} (0-mouse)", color="#A855F7", duration=0.55)
                    if res.get("invoked"):
                        results.append({"index": idx, "op": op, "ok": True, "method": res.get("method", "Invoke"), "name": res["name"], "x": x, "y": y})
                    else:
                        wio.mouse_click(x, y, button="left", clicks=1)
                        if restore_cursor:
                            wio.mouse_move(orig_cursor[0], orig_cursor[1])
                        results.append({"index": idx, "op": op, "ok": True, "method": "SendInput-fallback", "name": res["name"], "x": x, "y": y})
                elif op == "set_text":
                    name = str(act["name"])
                    val = str(act["value"])
                    elem_type = str(act.get("type", act.get("role", "")))
                    r = self.uia.set_value(name, val, exact=bool(act.get("exact", False)), hwnd=act_hwnd, window=act_win, elem_type=elem_type)
                    results.append({"index": idx, "op": op, **r})
                elif op == "click_id":
                    elem_id = act["id"]
                    r = self.uia.invoke_id(elem_id)
                    if r.get("found") and r.get("invoked"):
                        x, y = int(r["x"]), int(r["y"])
                        self.overlay.show_ring(x, y, label=f"{r['name']} (cached)", color="#2DD4BF", duration=0.5)
                        results.append({"index": idx, "op": op, "ok": True, "id": elem_id, "method": r.get("method", "Invoke"), "cached": True, "name": r["name"], "x": x, "y": y})
                    elif r.get("error") == "stale_element":
                        results.append({"index": idx, "op": op, "ok": False, "id": elem_id, "error": "stale_element"})
                        break
                    else:
                        found = self.uia.get_by_id(elem_id)
                        if not found:
                            results.append({"index": idx, "op": op, "ok": False, "id": elem_id, "error": r.get("error", "stale_element")})
                            break
                        x, y = int(found["x"]), int(found["y"])
                        self.overlay.show_ring(x, y, label=found["name"], color="#22C55E", duration=0.55)
                        wio.mouse_click(x, y, button=str(act.get("button", "left")), clicks=int(act.get("clicks", 1)))
                        if restore_cursor:
                            wio.mouse_move(orig_cursor[0], orig_cursor[1])
                        else:
                            last_agent_pos = (x, y)
                        results.append({"index": idx, "op": op, "ok": True, "id": elem_id, "cached": False, "name": found["name"], "x": x, "y": y})
                elif op in ("move", "drag", "scroll", "type", "hotkey") and not wio.SELF_ELEVATED and wio.is_window_elevated(act_hwnd or wio.user32.GetForegroundWindow()):
                    chk_hwnd = int(act_hwnd or wio.user32.GetForegroundWindow())
                    results.append({"index": idx, "op": op, "ok": False, "error": "elevated_target", "hwnd": chk_hwnd})
                    return {
                        "ok": False, "error": "elevated_target", "hwnd": chk_hwnd,
                        "executed": executed, "total_ms": round((time.monotonic() - t_batch_start) * 1000, 1),
                        "results": results,
                    }
                elif op == "move":
                    x, y = int(act["x"]), int(act["y"])
                    wio.mouse_move(x, y)
                    last_agent_pos = (x, y)
                    results.append({"index": idx, "op": op, "x": x, "y": y})
                elif op == "drag":
                    x1, y1, x2, y2 = int(act["x1"]), int(act["y1"]), int(act["x2"]), int(act["y2"])
                    self.overlay.show_ring(x1, y1, label="drag start", color="#A855F7", duration=0.45)
                    wio.mouse_drag(x1, y1, x2, y2, duration=float(act.get("duration", 0.25)))
                    self.overlay.show_ring(x2, y2, label="drag end", color="#A855F7", duration=0.45)
                    last_agent_pos = (x2, y2)
                    results.append({"index": idx, "op": op})
                elif op == "scroll":
                    dy = int(act.get("dy", -3))
                    x = int(act["x"]) if "x" in act else None
                    y = int(act["y"]) if "y" in act else None
                    wio.mouse_scroll(dy, x=x, y=y)
                    if x is not None and y is not None:
                        last_agent_pos = (x, y)
                    results.append({"index": idx, "op": op, "dy": dy})
                elif op == "type":
                    text = str(act.get("text", ""))
                    delay_ms = float(act.get("delay_ms", 2.0))
                    wio.type_text(text, delay_ms=delay_ms)
                    results.append({"index": idx, "op": op, "len": len(text)})
                elif op == "hotkey":
                    raw_keys = act.get("keys") if "keys" in act else act.get("combo", "")
                    if isinstance(raw_keys, (list, tuple)):
                        combo = "+".join(str(k).strip() for k in raw_keys if str(k).strip())
                    else:
                        combo = str(raw_keys).strip()
                    if not combo:
                        results.append({"index": idx, "op": op, "ok": False, "error": "empty hotkey"})
                        break
                    try:
                        wio.press_hotkey(combo)
                        results.append({"index": idx, "op": op, "ok": True, "keys": combo})
                    except Exception as e:
                        results.append({"index": idx, "op": op, "ok": False, "keys": combo, "error": str(e)})
                        break
                elif op == "sleep":
                    ms = float(act.get("ms", 150))
                    time.sleep(ms / 1000.0)
                    results.append({"index": idx, "op": op, "ms": ms})
                elif op == "wait_settle":
                    timeout_ms = max(10.0, float(act.get("timeout_ms", 600.0)))
                    quiet_ms = max(10.0, float(act.get("quiet_ms", 60.0)))
                    t0 = time.monotonic()
                    deadline = t0 + (timeout_ms / 1000.0)
                    quiet_s = quiet_ms / 1000.0
                    settled = False
                    while True:
                        now = time.monotonic()
                        if now - self.last_win_event_ts >= quiet_s and (now - t0) >= min(quiet_s, 0.015):
                            settled = True
                            break
                        if now >= deadline:
                            break
                        rem = min(0.01, max(0.002, deadline - now))
                        self.win_event.clear()
                        self.win_event.wait(timeout=rem)
                    elapsed_ms = round((time.monotonic() - t0) * 1000.0, 1)
                    results.append({"index": idx, "op": op, "ok": True, "settled": settled, "elapsed_ms": elapsed_ms})
                elif op == "wait_window":
                    title = str(act.get("title", act_win))
                    timeout_s = float(act.get("timeout_s", 4.0))
                    t0 = time.monotonic()
                    matched = None
                    while time.monotonic() - t0 < timeout_s:
                        self.win_event.clear()
                        wl = self.uia.windows()
                        for winfo in wl.get("windows", []):
                            if title.lower() in winfo.get("title", "").lower():
                                matched = winfo
                                break
                        if matched:
                            break
                        rem = min(0.08, max(0.005, timeout_s - (time.monotonic() - t0)))
                        self.win_event.wait(timeout=rem)
                    results.append({
                        "index": idx, "op": op,
                        "ok": matched is not None,
                        "found": matched is not None,
                        "window": matched,
                        "elapsed_s": round(time.monotonic() - t0, 3),
                    })
                    if not matched:
                        break
                elif op == "wait_text":
                    name = str(act["name"])
                    exact = bool(act.get("exact", False))
                    elem_type = str(act.get("type", act.get("role", "")))
                    timeout_s = float(act.get("timeout_s", 5.0))
                    t0 = time.monotonic()
                    found = None
                    while time.monotonic() - t0 < timeout_s:
                        r = self.uia.find(name, exact=exact, hwnd=act_hwnd, window=act_win, elem_type=elem_type)
                        if r.get("ok") and r.get("match"):
                            found = r["match"]
                            break
                        time.sleep(0.02)
                    results.append({
                        "index": idx, "op": op,
                        "ok": found is not None,
                        "found": found is not None,
                        "match": found,
                        "elapsed_s": round(time.monotonic() - t0, 3),
                    })
                    if not found:
                        break
                elif op == "wait_change":
                    wc = self.wait_for_change(
                        timeout_s=float(act.get("timeout_s", 2.5)),
                        min_pct=float(act.get("min_pct", 0.25)),
                    )
                    results.append({"index": idx, "op": op, **wc})
                elif op == "say":
                    msg = str(act.get("text", ""))
                    self.say(msg, state=str(act.get("state", "speaking")), chime=bool(act.get("chime", False)))
                    results.append({"index": idx, "op": op, "text": msg})
                elif op == "diagram":
                    title = str(act.get("title", "Plan"))
                    steps = [str(s) for s in act.get("steps", [])]
                    self.diagram(title, steps, duration=float(act.get("duration", 7.0)))
                    results.append({"index": idx, "op": op, "title": title, "steps": len(steps)})
                elif op == "highlight":
                    if "w" in act and "h" in act:
                        self.overlay.show_box(
                            int(act["x"]), int(act["y"]), int(act["w"]), int(act["h"]),
                            label=str(act.get("label", "")),
                            color=str(act.get("color", "#00E5FF")),
                            duration=float(act.get("duration", 1.5)),
                        )
                    else:
                        self.overlay.show_ring(
                            int(act["x"]), int(act["y"]),
                            label=str(act.get("label", "")),
                            color=str(act.get("color", "#00E5FF")),
                            duration=float(act.get("duration", 1.0)),
                        )
                    results.append({"index": idx, "op": op})
                else:
                    results.append({"index": idx, "error": f"unknown op: {op}"})

                if results:
                    results[-1]["ms"] = round((time.monotonic() - t_step) * 1000, 1)
                executed += 1
        finally:
            with self.lock:
                self.acting = False
                is_paused = self.paused
                reason = self.pause_reason
                fps = self.measured_fps
            if is_paused:
                self.overlay.set_status("paused", f"SKYEYE  •  PAUSED ({reason})")
            else:
                self.overlay.set_status("watching", f"SKYEYE  •  {fps:.1f} FPS  •  WATCHING")

        diff_pct = 0.0
        diff_bbox = None
        if (want_diff or capture_after) and baseline is not None:
            if settle_ms > 0:
                time.sleep(settle_ms / 1000.0)
            _, curr, _, _ = self._capture_on_demand(need_bgr=False)
            if curr.shape == baseline.shape:
                diff_pct, diff_bbox = _compute_diff(
                    baseline, curr, w / baseline.shape[1], h / baseline.shape[0]
                )
                self.last_diff_pct = diff_pct
                self.last_diff_bbox = diff_bbox

        total_ms = round((time.monotonic() - t_batch_start) * 1000, 1)
        self.overlay.set_metrics(self.measured_fps, total_ms)
        resp: Dict[str, Any] = {
            "ok": True,
            "executed": executed,
            "total_ms": total_ms,
            "paused": self.paused,
            "results": results,
            "diff_pct": diff_pct,
            "diff_bbox": diff_bbox,
        }
        if capture_after:
            resp["frame"] = self.save_frame(grid=grid, name="after.jpg")
        return resp


ENGINE: Optional[SkyEyeEngine] = None
SERVER: Optional[ThreadingHTTPServer] = None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, fmt: str, *args: Any) -> None:
        return  # quiet

    def _send_json(self, data: Dict[str, Any], code: int = 200, close: bool = False) -> None:
        body = json.dumps(data).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        if close:
            self.send_header("Connection", "close")
            self.close_connection = True
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self) -> Dict[str, Any]:
        length = int(self.headers.get("Content-Length", "0"))
        if length <= 0:
            return {}
        return json.loads(self.rfile.read(length).decode("utf-8"))

    def _allowed_host(self) -> bool:
        host = (self.headers.get("Host") or "").lower().split(":")[0]
        if host not in ("127.0.0.1", "localhost", ""):
            return False
        # CSRF shield: block any cross-origin browser fetch()/form POSTs
        if self.headers.get("Origin") or self.headers.get("Sec-Fetch-Site"):
            return False
        return True

    def _authorized(self) -> bool:
        if not AUTH_TOKEN:
            return True
        auth = self.headers.get("Authorization") or ""
        if not auth.startswith("Bearer "):
            return False
        token = auth[7:].strip()
        return hmac.compare_digest(token, AUTH_TOKEN)

    def do_GET(self) -> None:
        if not self._allowed_host():
            self._send_json({"ok": False, "error": "forbidden host"}, code=403)
            return
        parsed = urlparse(self.path)
        qs = parse_qs(parsed.query)
        assert ENGINE is not None
        if parsed.path == "/status":
            self._send_json(ENGINE.status())
            return
        if not self._authorized():
            self._send_json({"ok": False, "error": "unauthorized"}, code=401)
            return
        if parsed.path == "/windows":
            wl = ENGINE.uia.windows()
            if wl.get("ok"):
                my_pid = os.getpid()
                filtered = []
                for winfo in wl.get("windows", []):
                    title_l = str(winfo.get("title", "")).strip().lower()
                    if int(winfo.get("pid", 0)) == my_pid and title_l == "tk":
                        continue
                    winfo["elevated"] = wio.is_window_elevated(int(winfo.get("hwnd", 0)))
                    filtered.append(winfo)
                wl["windows"] = filtered
                wl["count"] = len(filtered)
            self._send_json(wl)
        elif parsed.path == "/ui":
            max_items = int(qs.get("max", ["120"])[0])
            fmt = qs.get("format", ["text"])[0]
            hwnd = int(qs.get("hwnd", ["0"])[0])
            win = qs.get("window", [""])[0]
            if not hwnd and not win:
                hwnd = _top_visible_non_self_hwnd()
            if fmt == "json":
                self._send_json(ENGINE.uia.tree(max_items=max_items, hwnd=hwnd, window=win))
            else:
                self._send_json(ENGINE.uia.tree_text(max_items=max_items, hwnd=hwnd, window=win))
        elif parsed.path == "/frame":
            grid = qs.get("grid", ["0"])[0] in ("1", "true", "yes")
            diff_only = qs.get("diff", ["0"])[0] in ("1", "true", "yes")
            maxw = int(qs.get("maxw", ["1280"])[0])
            quality = int(qs.get("q", ["80"])[0])
            crop = ENGINE.last_diff_bbox if diff_only else None
            name = "diff.jpg" if diff_only else ("grid.jpg" if grid else "latest.jpg")
            self._send_json(ENGINE.save_frame(grid=grid, crop_bbox=crop, max_width=maxw, quality=quality, name=name))
        else:
            self._send_json({"ok": False, "error": "not found"}, code=404)

    def do_POST(self) -> None:
        if not self._allowed_host():
            self._send_json({"ok": False, "error": "forbidden host"}, code=403)
            return
        if not self._authorized():
            self._send_json({"ok": False, "error": "unauthorized"}, code=401)
            return
        parsed = urlparse(self.path)
        assert ENGINE is not None
        try:
            body = self._read_json()
        except Exception as e:
            self._send_json({"ok": False, "error": f"bad json: {e}"}, code=400)
            return

        if parsed.path == "/launch":
            self._send_json(_launch_app(
                str(body.get("path", body.get("app", ""))),
                args=body.get("args"),
                background=bool(body.get("background", True)),
            ))
        elif parsed.path == "/act":
            try:
                actions = body.get("actions", [])
                cap = bool(body.get("capture_after", False))
                grid = bool(body.get("grid", False))
                restore_cursor = bool(body.get("restore_cursor", False))
                want_diff = bool(body.get("diff", False))
                settle_ms = float(body.get("settle_ms", 80.0))
                win = str(body.get("window", ""))
                hwnd = int(body.get("hwnd", 0))
                self._send_json(ENGINE.run_actions(
                    actions, capture_after=cap, grid=grid,
                    restore_cursor=restore_cursor, default_window=win, default_hwnd=hwnd,
                    want_diff=want_diff, settle_ms=settle_ms,
                ))
            except Exception as e:
                self._send_json({"ok": False, "error": f"{type(e).__name__}: {e}"}, code=500)
        elif parsed.path == "/highlight":
            if "w" in body and "h" in body:
                ENGINE.overlay.show_box(
                    int(body["x"]), int(body["y"]), int(body["w"]), int(body["h"]),
                    label=str(body.get("label", "")),
                    color=str(body.get("color", "#00E5FF")),
                    duration=float(body.get("duration", 1.8)),
                )
            else:
                ENGINE.overlay.show_ring(
                    int(body["x"]), int(body["y"]),
                    label=str(body.get("label", "")),
                    color=str(body.get("color", "#00E5FF")),
                    duration=float(body.get("duration", 1.0)),
                )
            self._send_json({"ok": True})
        elif parsed.path == "/wait_change":
            self._send_json(ENGINE.wait_for_change(
                timeout_s=float(body.get("timeout_s", 3.0)),
                min_pct=float(body.get("min_pct", 0.25)),
            ))
        elif parsed.path == "/say":
            ENGINE.say(
                str(body.get("text", "")),
                state=str(body.get("state", "speaking")),
                chime=bool(body.get("chime", False)),
            )
            self._send_json({"ok": True})
        elif parsed.path == "/diagram":
            ENGINE.diagram(
                str(body.get("title", "Plan")),
                [str(s) for s in body.get("steps", [])],
                duration=float(body.get("duration", 7.0)),
            )
            self._send_json({"ok": True})
        elif parsed.path == "/pause":
            ENGINE.pause(str(body.get("reason", "manual")))
            self._send_json({"ok": True, "paused": True})
        elif parsed.path == "/resume":
            ENGINE.resume()
            self._send_json({"ok": True, "paused": False})
        elif parsed.path == "/stop":
            self._send_json({"ok": True, "stopping": True}, close=True)
            threading.Thread(target=self._shutdown, daemon=True).start()
        else:
            self._send_json({"ok": False, "error": "not found"}, code=404)

    def _shutdown(self) -> None:
        time.sleep(0.1)
        if ENGINE:
            ENGINE.stop()
        if SERVER:
            SERVER.shutdown()


def main() -> None:
    global ENGINE, SERVER
    _init_auth_token()
    no_overlay = "--no-overlay" in os.sys.argv
    ENGINE = SkyEyeEngine(fps=5.0, use_overlay=not no_overlay)
    ENGINE.start()
    SERVER = ThreadingHTTPServer((HOST, PORT), Handler)
    print(f"SkyEye daemon listening on http://{HOST}:{PORT} (overlay={'off' if no_overlay else 'on'}, auth=bearer)", flush=True)
    try:
        SERVER.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        ENGINE.stop()
        SERVER.server_close()


if __name__ == "__main__":
    main()
