"""Fast DPI-aware Win32 screen capture & input control via ctypes (zero extra deps)."""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import time
from typing import Tuple

import numpy as np

# Enable Per-Monitor DPI awareness v2 (SetProcessDpiAwarenessContext = -4)
try:
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
except Exception:
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(2)
    except Exception:
        try:
            ctypes.windll.user32.SetProcessDPIAware()
        except Exception:
            pass

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32

# Constants
SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79
SM_CXSCREEN = 0
SM_CYSCREEN = 1

SRCCOPY = 0x00CC0020
CAPTUREBLT = 0x40000000
DIB_RGB_COLORS = 0

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1

MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_MIDDLEDOWN = 0x0020
MOUSEEVENTF_MIDDLEUP = 0x0040
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_HWHEEL = 0x01000
MOUSEEVENTF_ABSOLUTE = 0x8000
MOUSEEVENTF_VIRTUALDESK = 0x4000

KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004

VK_ESCAPE = 0x1B

VK_MAP = {
    "ctrl": 0x11,
    "control": 0x11,
    "shift": 0x10,
    "alt": 0x12,
    "win": 0x5B,
    "meta": 0x5B,
    "super": 0x5B,
    "enter": 0x0D,
    "return": 0x0D,
    "tab": 0x09,
    "esc": 0x1B,
    "escape": 0x1B,
    "space": 0x20,
    "backspace": 0x08,
    "bs": 0x08,
    "delete": 0x2E,
    "del": 0x2E,
    "insert": 0x2D,
    "home": 0x24,
    "end": 0x23,
    "pageup": 0x21,
    "pgup": 0x21,
    "pagedown": 0x22,
    "pgdn": 0x22,
    "left": 0x25,
    "up": 0x26,
    "right": 0x27,
    "down": 0x28,
    "capslock": 0x14,
    "printscreen": 0x2C,
    "f1": 0x70, "f2": 0x71, "f3": 0x72, "f4": 0x73,
    "f5": 0x74, "f6": 0x75, "f7": 0x76, "f8": 0x77,
    "f9": 0x78, "f10": 0x79, "f11": 0x7A, "f12": 0x7B,
}

EXTENDED_VKS = {0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E, 0x5B, 0x5C}


class BITMAPINFOHEADER(ctypes.Structure):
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


class BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wt.DWORD * 3)]


ULONG_PTR = ctypes.c_uint64 if ctypes.sizeof(ctypes.c_void_p) == 8 else ctypes.c_uint32


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wt.LONG),
        ("dy", wt.LONG),
        ("mouseData", wt.DWORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wt.WORD),
        ("wScan", wt.WORD),
        ("dwFlags", wt.DWORD),
        ("time", wt.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [("uMsg", wt.DWORD), ("wParamL", wt.WORD), ("wParamH", wt.WORD)]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT), ("hi", HARDWAREINPUT)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wt.DWORD), ("u", _INPUT_UNION)]


def screen_rect() -> Tuple[int, int, int, int]:
    """Return primary screen (x, y, w, h)."""
    return (0, 0, user32.GetSystemMetrics(SM_CXSCREEN), user32.GetSystemMetrics(SM_CYSCREEN))


def virtual_screen_rect() -> Tuple[int, int, int, int]:
    """Return full virtual desktop (x, y, w, h)."""
    return (
        user32.GetSystemMetrics(SM_XVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_YVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_CXVIRTUALSCREEN),
        user32.GetSystemMetrics(SM_CYVIRTUALSCREEN),
    )


def get_cursor_pos() -> Tuple[int, int]:
    pt = wt.POINT()
    user32.GetCursorPos(ctypes.byref(pt))
    return (pt.x, pt.y)


def is_esc_pressed() -> bool:
    return bool(user32.GetAsyncKeyState(VK_ESCAPE) & 0x8000)


# ---- UIPI / Elevation detection (Iteration 3) ----
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)

PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
TOKEN_QUERY = 0x0008
TokenElevation = 20
ERROR_ACCESS_DENIED = 5


class _TOKEN_ELEVATION(ctypes.Structure):
    _fields_ = [("TokenIsElevated", wt.DWORD)]


def _is_process_elevated(hproc: int) -> bool:
    token = wt.HANDLE()
    if not advapi32.OpenProcessToken(wt.HANDLE(hproc), TOKEN_QUERY, ctypes.byref(token)):
        return ctypes.get_last_error() == ERROR_ACCESS_DENIED
    try:
        elev = _TOKEN_ELEVATION()
        ret_len = wt.DWORD(0)
        ok = advapi32.GetTokenInformation(
            token, TokenElevation, ctypes.byref(elev), ctypes.sizeof(elev), ctypes.byref(ret_len)
        )
        return bool(ok and elev.TokenIsElevated)
    finally:
        kernel32.CloseHandle(token)


def is_self_elevated() -> bool:
    """Return True if the current process is running elevated (Admin)."""
    try:
        return bool(ctypes.windll.shell32.IsUserAnAdmin())
    except Exception:
        return False


SELF_ELEVATED: bool = is_self_elevated()


def is_window_elevated(hwnd: int) -> bool:
    """Detect whether the process owning hwnd is elevated/protected (UIPI target)."""
    if not hwnd:
        return False
    pid = wt.DWORD(0)
    user32.GetWindowThreadProcessId(wt.HWND(hwnd), ctypes.byref(pid))
    if not pid.value:
        return False
    hproc = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid.value)
    if not hproc:
        return ctypes.get_last_error() == ERROR_ACCESS_DENIED
    try:
        return _is_process_elevated(hproc)
    finally:
        kernel32.CloseHandle(wt.HANDLE(hproc))


class ScreenCapturer:
    """Reusable GDI BitBlt capturer for fast repeated grabs (~10-20ms at 1080p)."""

    def __init__(self, primary_only: bool = True):
        self.primary_only = primary_only
        self._desktop_dc = None
        self._mem_dc = None
        self._bmp = None
        self._old_bmp = None
        self._w = 0
        self._h = 0
        self._x = 0
        self._y = 0
        self._bmi = None
        self._buf = None
        self._setup()

    def _setup(self) -> None:
        self.close()
        x, y, w, h = screen_rect() if self.primary_only else virtual_screen_rect()
        self._x, self._y, self._w, self._h = x, y, w, h
        self._desktop_dc = user32.GetDC(0)
        self._mem_dc = gdi32.CreateCompatibleDC(self._desktop_dc)
        self._bmp = gdi32.CreateCompatibleBitmap(self._desktop_dc, w, h)
        self._old_bmp = gdi32.SelectObject(self._mem_dc, self._bmp)

        bmi = BITMAPINFO()
        bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bmi.bmiHeader.biWidth = w
        bmi.bmiHeader.biHeight = -h  # top-down DIB
        bmi.bmiHeader.biPlanes = 1
        bmi.bmiHeader.biBitCount = 32
        bmi.bmiHeader.biCompression = 0  # BI_RGB
        self._bmi = bmi
        self._buf = ctypes.create_string_buffer(w * h * 4)

    @property
    def bounds(self) -> Tuple[int, int, int, int]:
        return (self._x, self._y, self._w, self._h)

    def grab_bgr(self) -> np.ndarray:
        """Capture current desktop as an (H, W, 3) uint8 BGR numpy array."""
        x, y, w, h = screen_rect() if self.primary_only else virtual_screen_rect()
        if (x, y, w, h) != (self._x, self._y, self._w, self._h):
            self._setup()

        gdi32.BitBlt(
            self._mem_dc, 0, 0, self._w, self._h,
            self._desktop_dc, self._x, self._y,
            SRCCOPY | CAPTUREBLT,
        )
        gdi32.GetDIBits(
            self._mem_dc, self._bmp, 0, self._h,
            self._buf, ctypes.byref(self._bmi), DIB_RGB_COLORS,
        )
        arr = np.frombuffer(self._buf, dtype=np.uint8).reshape((self._h, self._w, 4))
        return arr[:, :, :3].copy()  # BGR

    def close(self) -> None:
        if self._mem_dc and self._old_bmp:
            gdi32.SelectObject(self._mem_dc, self._old_bmp)
        if self._bmp:
            gdi32.DeleteObject(self._bmp)
        if self._mem_dc:
            gdi32.DeleteDC(self._mem_dc)
        if self._desktop_dc:
            user32.ReleaseDC(0, self._desktop_dc)
        self._desktop_dc = self._mem_dc = self._bmp = self._old_bmp = None


def _send_inputs(*inputs: INPUT) -> None:
    arr = (INPUT * len(inputs))(*inputs)
    user32.SendInput(len(inputs), arr, ctypes.sizeof(INPUT))


def _to_abs_virtual(x: int, y: int) -> Tuple[int, int]:
    vx, vy, vw, vh = virtual_screen_rect()
    ax = int(((x - vx) * 65535) / max(1, vw - 1))
    ay = int(((y - vy) * 65535) / max(1, vh - 1))
    return max(0, min(65535, ax)), max(0, min(65535, ay))


def mouse_move(x: int, y: int) -> None:
    ax, ay = _to_abs_virtual(x, y)
    inp = INPUT(type=INPUT_MOUSE)
    inp.u.mi = MOUSEINPUT(
        dx=ax, dy=ay, mouseData=0,
        dwFlags=MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        time=0, dwExtraInfo=0,
    )
    _send_inputs(inp)


def mouse_click(x: int, y: int, button: str = "left", clicks: int = 1) -> None:
    mouse_move(x, y)
    time.sleep(0.015)
    if button == "right":
        down, up = MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP
    elif button == "middle":
        down, up = MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP
    else:
        down, up = MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP

    for i in range(max(1, clicks)):
        i_down = INPUT(type=INPUT_MOUSE)
        i_down.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=down, time=0, dwExtraInfo=0)
        i_up = INPUT(type=INPUT_MOUSE)
        i_up.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=up, time=0, dwExtraInfo=0)
        _send_inputs(i_down, i_up)
        if i + 1 < clicks:
            time.sleep(0.04)


def mouse_drag(x1: int, y1: int, x2: int, y2: int, duration: float = 0.2, steps: int = 12) -> None:
    mouse_move(x1, y1)
    time.sleep(0.02)
    down = INPUT(type=INPUT_MOUSE)
    down.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=MOUSEEVENTF_LEFTDOWN, time=0, dwExtraInfo=0)
    _send_inputs(down)

    dt = max(0.005, duration / max(1, steps))
    for i in range(1, steps + 1):
        t = i / steps
        cx = int(x1 + (x2 - x1) * t)
        cy = int(y1 + (y2 - y1) * t)
        mouse_move(cx, cy)
        time.sleep(dt)

    up = INPUT(type=INPUT_MOUSE)
    up.u.mi = MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=MOUSEEVENTF_LEFTUP, time=0, dwExtraInfo=0)
    _send_inputs(up)


def mouse_scroll(dy: int, x: int | None = None, y: int | None = None) -> None:
    """Scroll vertically: positive dy scrolls UP, negative dy scrolls DOWN (in wheel notches)."""
    if x is not None and y is not None:
        mouse_move(x, y)
        time.sleep(0.01)
    inp = INPUT(type=INPUT_MOUSE)
    inp.u.mi = MOUSEINPUT(
        dx=0, dy=0, mouseData=wt.DWORD(int(dy * 120) & 0xFFFFFFFF),
        dwFlags=MOUSEEVENTF_WHEEL, time=0, dwExtraInfo=0,
    )
    _send_inputs(inp)


def type_text(text: str, delay_ms: float = 2.0) -> None:
    """Type Unicode text via SendInput KEYEVENTF_UNICODE.
    When delay_ms <= 0, batches the whole string into a SINGLE SendInput syscall (<1 ms!).
    """
    if not text:
        return
    if delay_ms <= 0:
        inputs: list[INPUT] = []
        for ch in text:
            if ch == "\n":
                vk = 0x0D
                d = INPUT(type=INPUT_KEYBOARD)
                d.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=0, time=0, dwExtraInfo=0)
                u = INPUT(type=INPUT_KEYBOARD)
                u.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
                inputs.extend((d, u))
            else:
                code = ord(ch)
                d = INPUT(type=INPUT_KEYBOARD)
                d.u.ki = KEYBDINPUT(wVk=0, wScan=code, dwFlags=KEYEVENTF_UNICODE, time=0, dwExtraInfo=0)
                u = INPUT(type=INPUT_KEYBOARD)
                u.u.ki = KEYBDINPUT(wVk=0, wScan=code, dwFlags=KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
                inputs.extend((d, u))
        if inputs:
            # Chunk safely at 512 events per syscall
            for i in range(0, len(inputs), 512):
                chunk = inputs[i : i + 512]
                arr = (INPUT * len(chunk))(*chunk)
                user32.SendInput(len(chunk), arr, ctypes.sizeof(INPUT))
        return

    for ch in text:
        if ch == "\n":
            press_hotkey("enter")
            continue
        code = ord(ch)
        down = INPUT(type=INPUT_KEYBOARD)
        down.u.ki = KEYBDINPUT(wVk=0, wScan=code, dwFlags=KEYEVENTF_UNICODE, time=0, dwExtraInfo=0)
        up = INPUT(type=INPUT_KEYBOARD)
        up.u.ki = KEYBDINPUT(wVk=0, wScan=code, dwFlags=KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, time=0, dwExtraInfo=0)
        _send_inputs(down, up)
        time.sleep(delay_ms / 1000.0)


def _key_to_vk(key: str) -> int:
    k = key.strip().lower()
    if k in VK_MAP:
        return VK_MAP[k]
    if len(k) == 1:
        res = user32.VkKeyScanW(ord(k))
        if res != -1:
            return res & 0xFF
        return ord(k.upper())
    raise ValueError(f"Unknown key name: {key!r}")


def press_hotkey(combo: str | list[str] | tuple[str, ...]) -> None:
    """Press a key or chord like 'ctrl+shift+p', ['ctrl', 'shift', 'p'], 'alt+tab', 'enter', 'esc'."""
    if isinstance(combo, (list, tuple)):
        parts = [str(p).strip() for p in combo if str(p).strip()]
    else:
        parts = [p.strip() for p in str(combo).split("+") if p.strip()]
    if not parts:
        raise ValueError("Empty hotkey")
    vks = [_key_to_vk(p) for p in parts]
    downs = []
    for vk in vks:
        flags = KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0
        inp = INPUT(type=INPUT_KEYBOARD)
        inp.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=flags, time=0, dwExtraInfo=0)
        downs.append(inp)
    ups = []
    for vk in reversed(vks):
        flags = KEYEVENTF_KEYUP | (KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0)
        inp = INPUT(type=INPUT_KEYBOARD)
        inp.u.ki = KEYBDINPUT(wVk=vk, wScan=0, dwFlags=flags, time=0, dwExtraInfo=0)
        ups.append(inp)
    _send_inputs(*downs)
    time.sleep(0.025)
    _send_inputs(*ups)
