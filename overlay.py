"""SkyEye v1.0.0 overlay: pure borderless floating orb + speech/diagram bubbles."""

from __future__ import annotations

import ctypes
import math
import queue
import random
import threading
import time
import tkinter as tk
from typing import Callable, List, Optional

try:
    import winsound
except ImportError:
    winsound = None

from win32_io import screen_rect

user32 = ctypes.windll.user32

GWL_EXSTYLE = -20
WS_EX_LAYERED = 0x00080000
WS_EX_TRANSPARENT = 0x00000020
WS_EX_TOPMOST = 0x00000008
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_NOACTIVATE = 0x08000000

TRANSPARENT_KEY = "#010203"
BG_GLASS = "#031012"
WDA_EXCLUDEFROMCAPTURE = 0x11


def _exclude_from_capture(hwnd: int) -> None:
    """Hide SkyEye overlay from BitBlt/DXGI captures & screen recordings."""
    try:
        user32.SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
    except Exception:
        pass


def _make_click_through(hwnd: int) -> None:
    style = user32.GetWindowLongW(hwnd, GWL_EXSTYLE)
    style |= WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    user32.SetWindowLongW(hwnd, GWL_EXSTYLE, style)
    _exclude_from_capture(hwnd)


def _make_toolwindow_topmost(hwnd: int) -> None:
    style = user32.GetWindowLongW(hwnd, GWL_EXSTYLE)
    style |= WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    user32.SetWindowLongW(hwnd, GWL_EXSTYLE, style)
    _exclude_from_capture(hwnd)


def _ease_out_cubic(t: float) -> float:
    return 1.0 - (1.0 - t) ** 3


def _hex_lerp(c1: str, c2: str, t: float) -> str:
    t = max(0.0, min(1.0, t))
    r1, g1, b1 = int(c1[1:3], 16), int(c1[3:5], 16), int(c1[5:7], 16)
    r2, g2, b2 = int(c2[1:3], 16), int(c2[3:5], 16), int(c2[5:7], 16)
    return f"#{int(r1 + (r2 - r1) * t):02x}{int(g1 + (g2 - g1) * t):02x}{int(b1 + (b2 - b1) * t):02x}"


class SkydiveOverlay:
    """Pure floating borderless Jarvis dot-matrix orb + transient speech/diagram HUD."""

    def __init__(
        self,
        enabled: bool = True,
        on_pause_toggle: Optional[Callable[[], None]] = None,
        on_stop: Optional[Callable[[], None]] = None,
    ):
        self.enabled = enabled
        self._on_pause_toggle = on_pause_toggle
        self._on_stop = on_stop
        self._q: queue.Queue = queue.Queue()
        self._thread: Optional[threading.Thread] = None
        self._running = False

    def start(self) -> None:
        if not self.enabled or self._running:
            return
        self._running = True
        self._thread = threading.Thread(target=self._run_tk, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._running = False
        self._q.put(("quit",))

    def set_status(self, state: str, text: str = "") -> None:
        if self.enabled:
            self._q.put(("status", state, text))

    def say(self, message: str, state: str = "speaking", chime: bool = False) -> None:
        if self.enabled:
            self._q.put(("say", str(message), state, bool(chime)))

    def diagram(self, title: str, steps: List[str], duration: float = 7.0) -> None:
        """Sketch a clean connected step-flow diagram next to the orb (jarvis-explains style)."""
        if self.enabled:
            self._q.put(("diagram", str(title), [str(s) for s in steps[:6]], float(duration)))

    def set_metrics(self, fps: float, last_ms: Optional[float] = None) -> None:
        if self.enabled:
            self._q.put(("metrics", float(fps), last_ms))

    def move_agent_cursor(self, x: int, y: int, label: str = "", color: str = "#2DD4BF", duration: float = 0.09) -> None:
        if self.enabled:
            self._q.put(("cursor", x, y, label, color, duration))

    def show_ring(self, x: int, y: int, label: str = "", color: str = "#2DD4BF", duration: float = 0.55) -> None:
        if self.enabled:
            self._q.put(("cursor", x, y, label, color, 0.08))
            self._q.put(("ripple", x, y, color, duration))

    def show_box(self, x: int, y: int, w: int, h: int, label: str = "", color: str = "#2DD4BF", duration: float = 1.6) -> None:
        if self.enabled:
            self._q.put(("box", x, y, w, h, label, color, duration))

    def clear_marks(self) -> None:
        if self.enabled:
            self._q.put(("clear",))

    def _run_tk(self) -> None:
        try:
            root = tk.Tk()
        except Exception:
            return

        _, _, sw, sh = screen_rect()
        root.overrideredirect(True)
        root.geometry(f"{sw}x{sh}+0+0")
        root.attributes("-topmost", True)
        root.attributes("-transparentcolor", TRANSPARENT_KEY)
        root.configure(bg=TRANSPARENT_KEY)

        canvas = tk.Canvas(
            root, width=sw, height=sh, bg=TRANSPARENT_KEY,
            highlightthickness=0, bd=0,
        )
        canvas.pack(fill="both", expand=True)
        root.update_idletasks()
        try:
            hwnd = user32.GetParent(root.winfo_id()) or root.winfo_id()
            _make_click_through(hwnd)
        except Exception:
            pass

        # ---- PURE BORDERLESS FLOATING ORB (NO BOX!) ----
        orb_size = 120
        orb_win_h = 144  # extra room below for hover-only micro controls
        ox = sw - orb_size - 34
        oy = sh - orb_win_h - 56

        # Invisible 1%-alpha full-area hit catcher so grabbing ANYWHERE on the orb works!
        hit_win = tk.Toplevel(root)
        hit_win.overrideredirect(True)
        hit_win.geometry(f"{orb_size}x{orb_win_h}+{ox}+{oy}")
        hit_win.attributes("-topmost", True)
        hit_win.attributes("-alpha", 0.012)
        hit_win.configure(bg="#000000", cursor="fleur")
        hit_win.update_idletasks()
        try:
            h_hwnd = user32.GetParent(hit_win.winfo_id()) or hit_win.winfo_id()
            _make_toolwindow_topmost(h_hwnd)
        except Exception:
            pass

        orb_win = tk.Toplevel(root)
        orb_win.overrideredirect(True)
        orb_win.geometry(f"{orb_size}x{orb_win_h}+{ox}+{oy}")
        orb_win.attributes("-topmost", True)
        orb_win.attributes("-transparentcolor", TRANSPARENT_KEY)
        orb_win.configure(bg=TRANSPARENT_KEY)
        orb_win.update_idletasks()
        try:
            o_hwnd = user32.GetParent(orb_win.winfo_id()) or orb_win.winfo_id()
            _make_toolwindow_topmost(o_hwnd)
        except Exception:
            pass

        orb_c = tk.Canvas(orb_win, width=orb_size, height=orb_size, bg=TRANSPARENT_KEY, highlightthickness=0, bd=0)
        orb_c.place(x=0, y=0)

        # Build crisp LED dot-matrix sphere (exact EricTechPro/jarvis silhouette)
        grid_n = 17
        cell = (orb_size - 6) / grid_n
        pad = 3.0
        center_i = (grid_n - 1) / 2.0
        rng = random.Random(42)
        orb_dots: list[tuple[int, float, float]] = []  # (rect_id, dist, seed)
        for gy in range(grid_n):
            for gx in range(grid_n):
                dx = gx - center_i
                dy = gy - center_i
                dist = math.hypot(dx, dy)
                if dist > 8.1:
                    continue
                x0 = pad + gx * cell + 0.8
                y0 = pad + gy * cell + 0.8
                x1 = x0 + max(2.2, cell - 1.9)
                y1 = y0 + max(2.2, cell - 1.9)
                rid = orb_c.create_rectangle(x0, y0, x1, y1, fill=TRANSPARENT_KEY, outline="")
                orb_dots.append((rid, dist, rng.random() * math.tau))

        # Pixel audio level bar under the orb (transparent when idle)
        px_bar = tk.Canvas(orb_win, width=orb_size, height=8, bg=TRANSPARENT_KEY, highlightthickness=0, bd=0)
        px_bar.place(x=0, y=orb_size - 2)
        bar_cells: list[int] = []
        n_bar = 11
        start_bx = (orb_size - (n_bar * 8 - 3)) / 2.0
        for i in range(n_bar):
            bx = start_bx + i * 8
            bar_cells.append(px_bar.create_rectangle(bx, 2, bx + 5, 6, fill=TRANSPARENT_KEY, outline=""))

        # Hover-only micro pill (SFX / Pause / ×) — hidden by default so orb stays 100% pure!
        ctrl_frame = tk.Frame(orb_win, bg=BG_GLASS, highlightbackground="#134E4A", highlightthickness=1)

        ui_state = {
            "mode": "watching",
            "muted": False,
            "hovered": False,
            "full_msg": "",
            "shown_chars": 0,
            "last_char_ts": 0.0,
            "msg_hide_at": 0.0,
            "msg_ids": [],
            "diag_ids": [],
            "diag_hide_at": 0.0,
        }

        def play_chime() -> None:
            if ui_state["muted"] or winsound is None:
                return
            def _beep() -> None:
                try:
                    winsound.Beep(880, 65)
                    winsound.Beep(1175, 85)
                except Exception:
                    pass
            threading.Thread(target=_beep, daemon=True).start()

        def toggle_mute() -> None:
            ui_state["muted"] = not ui_state["muted"]
            btn_mute.configure(text="M" if ui_state["muted"] else "♪")

        btn_mute = tk.Button(
            ctrl_frame, text="♪", bg=BG_GLASS, fg="#5EEAD4",
            activebackground="#123236", activeforeground="#FFFFFF",
            relief="flat", bd=0, font=("Consolas", 8, "bold"), padx=6, pady=0,
            cursor="hand2", command=toggle_mute,
        )
        btn_mute.pack(side="left")

        btn_pause = tk.Button(
            ctrl_frame, text="❚❚", bg=BG_GLASS, fg="#CCFBF1",
            activebackground="#123236", activeforeground="#FFFFFF",
            relief="flat", bd=0, font=("Consolas", 7, "bold"), padx=6, pady=0,
            cursor="hand2",
            command=lambda: self._on_pause_toggle() if self._on_pause_toggle else None,
        )
        btn_pause.pack(side="left")

        btn_stop = tk.Button(
            ctrl_frame, text="×", bg=BG_GLASS, fg="#FDA4AF",
            activebackground="#351923", activeforeground="#FFFFFF",
            relief="flat", bd=0, font=("Consolas", 9, "bold"), padx=6, pady=0,
            cursor="hand2",
            command=lambda: self._on_stop() if self._on_stop else None,
        )
        btn_stop.pack(side="left")

        # Natural elastic toss + edge-bounce physics (keeps momentum, soft damped rebounds)
        drag = {
            "active": False,
            "ox": 0, "oy": 0,
            "x": float(ox), "y": float(oy),
            "vx": 0.0, "vy": 0.0,
            "last_rx": 0.0, "last_ry": 0.0, "last_t": 0.0,
            "bouncing": False,
        }

        def start_drag(ev) -> None:
            now_d = time.monotonic()
            drag["active"] = True
            drag["bouncing"] = False
            drag["ox"] = ev.x_root - hit_win.winfo_x()
            drag["oy"] = ev.y_root - hit_win.winfo_y()
            drag["x"] = float(hit_win.winfo_x())
            drag["y"] = float(hit_win.winfo_y())
            drag["vx"] = drag["vy"] = 0.0
            drag["last_rx"] = float(ev.x_root)
            drag["last_ry"] = float(ev.y_root)
            drag["last_t"] = now_d

        def do_drag(ev) -> None:
            now_d = time.monotonic()
            dt = max(0.008, now_d - drag["last_t"])
            ivx = (ev.x_root - drag["last_rx"]) / dt
            ivy = (ev.y_root - drag["last_ry"]) / dt
            drag["vx"] = drag["vx"] * 0.35 + ivx * 0.65
            drag["vy"] = drag["vy"] * 0.35 + ivy * 0.65
            drag["last_rx"] = float(ev.x_root)
            drag["last_ry"] = float(ev.y_root)
            drag["last_t"] = now_d
            nx = max(0.0, min(float(sw - orb_size), float(ev.x_root - drag["ox"])))
            ny = max(0.0, min(float(sh - orb_win_h), float(ev.y_root - drag["oy"])))
            drag["x"], drag["y"] = nx, ny
            pos = f"+{int(nx)}+{int(ny)}"
            hit_win.geometry(pos)
            orb_win.geometry(pos)

        def end_drag(_ev) -> None:
            drag["active"] = False
            speed = math.hypot(drag["vx"], drag["vy"])
            if speed > 1800.0:
                s = 1800.0 / speed
                drag["vx"] *= s
                drag["vy"] *= s
            drag["bouncing"] = speed >= 55.0

        def on_enter(_ev) -> None:
            ui_state["hovered"] = True
            ctrl_frame.place(x=17, y=orb_size + 5)
            orb_win.lift()

        def on_leave(_ev) -> None:
            # Delay hide slightly so user can click buttons smoothly
            def _maybe_hide() -> None:
                try:
                    px, py = orb_win.winfo_pointerx(), orb_win.winfo_pointery()
                    wx, wy = orb_win.winfo_x(), orb_win.winfo_y()
                    if not (wx - 4 <= px <= wx + orb_size + 4 and wy - 4 <= py <= wy + orb_win_h + 4):
                        ui_state["hovered"] = False
                        ctrl_frame.place_forget()
                except Exception:
                    pass
            orb_win.after(140, _maybe_hide)

        for w in (hit_win, orb_c, px_bar):
            w.bind("<ButtonPress-1>", start_drag)
            w.bind("<B1-Motion>", do_drag)
            w.bind("<ButtonRelease-1>", end_drag)

        for w in (hit_win, orb_win, ctrl_frame):
            w.bind("<Enter>", on_enter)
            w.bind("<Leave>", on_leave)

        # (dim_dot, mid_glow, bright_core, border_color)
        state_palette = {
            "watching": ("#0A3B3D", "#14B8A6", "#E6FFFA", "#134E4A"),
            "acting":   ("#09414F", "#22D3EE", "#F0FDFA", "#22D3EE"),
            "speaking": ("#0A464B", "#2DD4BF", "#FFFFFF", "#2DD4BF"),
            "paused":   ("#4A320A", "#F59E0B", "#FEF3C7", "#F59E0B"),
            "stopped":  ("#4F161E", "#EF4444", "#FEE2E2", "#EF4444"),
        }

        cur_state = {
            "x": float(sw // 2), "y": float(sh // 2),
            "sx": float(sw // 2), "sy": float(sh // 2),
            "tx": float(sw // 2), "ty": float(sh // 2),
            "t0": 0.0, "dur": 0.0, "hide_at": 0.0,
            "visible": False, "color": "#2DD4BF", "label": "", "ids": [],
        }

        def clear_ids(key: str) -> None:
            for cid in ui_state[key]:
                canvas.delete(cid)
            ui_state[key].clear()

        def draw_speech_bubble(text: str, accent: str) -> None:
            clear_ids("msg_ids")
            if not text:
                return
            bw = min(310, max(120, len(text) * 7 + 30))
            bh = 44 if len(text) > 36 else 34
            bx = drag["x"] - bw - 14
            if bx < 16:
                bx = min(sw - bw - 16, drag["x"] + orb_size + 14)
            by = max(20, min(sh - bh - 56, drag["y"] + (orb_size - bh) / 2.0))
            ui_state["msg_ids"] = [
                canvas.create_rectangle(bx, by, bx + bw, by + bh, fill=BG_GLASS, outline=accent, width=1),
                canvas.create_text(
                    bx + 12, by + bh / 2.0, text=text, fill="#ECFEFF",
                    font=("Segoe UI", 9), anchor="w", width=bw - 24,
                ),
            ]

        def draw_diagram(title: str, steps: List[str], accent: str) -> None:
            """Render a clean glowing flowchart diagram right next to the orb (jarvis-explains style)."""
            clear_ids("diag_ids")
            if not steps:
                return
            node_w, node_h, gap = 210, 32, 20
            pad_x, pad_y = 18, 16
            header_h = 26
            total_w = node_w + pad_x * 2
            total_h = header_h + len(steps) * node_h + max(0, len(steps) - 1) * gap + pad_y * 2
            dx = drag["x"] - total_w - 18
            if dx < 16:
                dx = min(sw - total_w - 16, drag["x"] + orb_size + 18)
            dy = max(20, min(sh - total_h - 60, drag["y"] + orb_size - total_h))

            ids = [
                canvas.create_rectangle(dx, dy, dx + total_w, dy + total_h, fill=BG_GLASS, outline=accent, width=1),
                canvas.create_text(dx + pad_x, dy + 16, text=title.upper(), fill="#5EEAD4", font=("Consolas", 8, "bold"), anchor="w"),
            ]
            ny = dy + header_h + pad_y // 2
            for i, step in enumerate(steps):
                nx = dx + pad_x
                ids.append(canvas.create_rectangle(nx, ny, nx + node_w, ny + node_h, fill="#062226", outline=accent, width=1))
                ids.append(canvas.create_text(
                    nx + 10, ny + node_h / 2.0,
                    text=f"{i + 1}. {step[:28]}", fill="#ECFEFF",
                    font=("Segoe UI", 8, "bold"), anchor="w",
                ))
                if i + 1 < len(steps):
                    ax = nx + node_w / 2.0
                    ay1 = ny + node_h
                    ay2 = ny + node_h + gap
                    ids.append(canvas.create_line(ax, ay1, ax, ay2 - 2, fill=accent, width=2, arrow=tk.LAST))
                ny += node_h + gap
            ui_state["diag_ids"] = ids

        def draw_cursor(x: float, y: float, color: str, label: str) -> None:
            for cid in cur_state["ids"]:
                canvas.delete(cid)
            cur_state["ids"].clear()
            if not cur_state["visible"]:
                return
            arrow = [
                x, y, x, y + 20, x + 5, y + 15, x + 9, y + 23,
                x + 12, y + 21.5, x + 8, y + 13.5, x + 15, y + 13.5,
            ]
            ids = [canvas.create_polygon(arrow, fill="#030C0E", outline=color, width=2, smooth=False)]
            if label:
                short = label[:24]
                lx = min(sw - 180, max(8, x + 18))
                ly = min(sh - 34, max(20, y + 16))
                bw = max(56, len(short) * 7 + 16)
                ids.append(canvas.create_rectangle(lx, ly, lx + bw, ly + 22, fill=BG_GLASS, outline=color, width=1))
                ids.append(canvas.create_text(lx + 8, ly + 11, text=short, fill="#ECFEFF", font=("Consolas", 8, "bold"), anchor="w"))
            cur_state["ids"] = ids

        ripples: list[tuple[float, float, float, float, str, int]] = []
        trail: list[tuple[float, float, int]] = []
        marks: list[tuple[float, list[int]]] = []

        def tick() -> None:
            now = time.monotonic()

            while True:
                try:
                    msg = self._q.get_nowait()
                except queue.Empty:
                    break
                kind = msg[0]
                if kind == "quit":
                    try:
                        hit_win.destroy()
                        orb_win.destroy()
                        root.quit()
                        root.destroy()
                    except Exception:
                        pass
                    return
                elif kind == "status":
                    _, state, _text = msg
                    ui_state["mode"] = state
                    btn_pause.configure(text="▶" if state == "paused" else "❚❚")
                elif kind == "metrics":
                    pass
                elif kind == "say":
                    _, text, state, chime = msg
                    ui_state["mode"] = state
                    ui_state["full_msg"] = text
                    ui_state["shown_chars"] = 0
                    ui_state["last_char_ts"] = now
                    ui_state["msg_hide_at"] = now + max(4.2, len(text) * 0.08 + 2.5)
                    if chime:
                        play_chime()
                elif kind == "diagram":
                    _, title, steps, dur = msg
                    accent = state_palette.get(ui_state["mode"], state_palette["watching"])[1]
                    draw_diagram(title, steps, accent)
                    ui_state["diag_hide_at"] = now + max(2.0, dur)
                elif kind == "cursor":
                    _, tx, ty, label, color, dur = msg
                    cur_state["sx"], cur_state["sy"] = cur_state["x"], cur_state["y"]
                    cur_state["tx"], cur_state["ty"] = float(tx), float(ty)
                    cur_state["t0"] = now
                    cur_state["dur"] = max(0.01, float(dur))
                    cur_state["color"] = color
                    cur_state["label"] = label
                    cur_state["visible"] = True
                    cur_state["hide_at"] = now + 2.8
                elif kind == "ripple":
                    _, rx, ry, color, dur = msg
                    cid = canvas.create_oval(rx - 6, ry - 6, rx + 6, ry + 6, outline=color, width=3)
                    ripples.append((now, max(0.2, float(dur)), float(rx), float(ry), color, cid))
                elif kind == "box":
                    _, x, y, w, h, label, color, dur = msg
                    ids = [canvas.create_rectangle(x, y, x + w, y + h, outline=color, width=3)]
                    if label:
                        ty = max(24, y - 14)
                        ids.append(canvas.create_rectangle(x, ty - 10, x + max(60, len(label) * 7 + 12), ty + 10, fill=color, outline=color, width=1))
                        ids.append(canvas.create_text(x + 6, ty, text=label, fill="#030C0E", font=("Consolas", 8, "bold"), anchor="w"))
                    marks.append((now + dur, ids))
                elif kind == "clear":
                    clear_ids("msg_ids")
                    clear_ids("diag_ids")
                    for _, ids in marks:
                        for cid in ids:
                            canvas.delete(cid)
                    marks.clear()

            # Smooth gravity-free toss + silky elastic edge-bounce physics (Jarvis feel)
            if drag["bouncing"] and not drag["active"]:
                dt = 0.016
                drag["x"] += drag["vx"] * dt
                drag["y"] += drag["vy"] * dt
                drag["vx"] *= 0.945
                drag["vy"] *= 0.945
                max_x = float(sw - orb_size)
                max_y = float(sh - orb_win_h)
                if drag["x"] < 0.0:
                    drag["x"] = 0.0
                    drag["vx"] = abs(drag["vx"]) * 0.80
                elif drag["x"] > max_x:
                    drag["x"] = max_x
                    drag["vx"] = -abs(drag["vx"]) * 0.80
                if drag["y"] < 0.0:
                    drag["y"] = 0.0
                    drag["vy"] = abs(drag["vy"]) * 0.80
                elif drag["y"] > max_y:
                    drag["y"] = max_y
                    drag["vy"] = -abs(drag["vy"]) * 0.80
                pos = f"+{int(drag['x'])}+{int(drag['y'])}"
                hit_win.geometry(pos)
                orb_win.geometry(pos)
                if math.hypot(drag["vx"], drag["vy"]) < 12.0:
                    drag["bouncing"] = False
                    drag["vx"] = drag["vy"] = 0.0
            elif not drag["active"] and not ui_state["hovered"]:
                # Subtle alive floating bob when idle
                bob_y = drag["y"] + math.sin(now * 2.2) * 3.5
                bob_y = max(0.0, min(float(sh - orb_win_h), bob_y))
                orb_win.geometry(f"+{int(drag['x'])}+{int(bob_y)}")

            # Animate pure floating LED dot-matrix orb
            mode = ui_state["mode"]
            dim_c, mid_c, core_c, _ = state_palette.get(mode, state_palette["watching"])
            active = mode in ("acting", "speaking")
            wave_speed = 6.5 if active else (1.2 if mode == "paused" else 2.8)
            core_r = 2.25 + (0.5 * math.sin(now * 8.5) if active else 0.22 * math.sin(now * 2.5))

            for rid, dist, seed in orb_dots:
                if dist <= core_r:
                    intensity = 1.0 - (dist / (core_r + 0.5)) * 0.22
                    col = _hex_lerp(mid_c, core_c, intensity)
                else:
                    wave = 0.5 + 0.5 * math.sin(dist * 1.4 - now * wave_speed)
                    sparkle = 0.5 + 0.5 * math.sin(now * (4.2 if active else 1.8) + seed)
                    falloff = max(0.0, 1.0 - (dist - 1.6) / 6.7)
                    b = (wave * 0.65 + sparkle * 0.35) * falloff
                    if b > 0.70:
                        col = _hex_lerp(mid_c, core_c, (b - 0.70) / 0.30)
                    elif b > 0.25:
                        col = _hex_lerp(dim_c, mid_c, (b - 0.25) / 0.45)
                    elif b > 0.13:
                        col = dim_c
                    else:
                        col = TRANSPARENT_KEY  # invisible dot -> pure floating light orb!
                orb_c.itemconfig(rid, fill=col)

            # Floating pixel audio bar (shows when active/speaking)
            mid_idx = (n_bar - 1) / 2.0
            for i, bcid in enumerate(bar_cells):
                d = abs(i - mid_idx) / mid_idx
                if active:
                    level = max(0.0, (1.0 - d * 0.85) * (0.5 + 0.5 * math.sin(now * 9.5 + i * 0.7)))
                    col = _hex_lerp(dim_c, mid_c, level) if level > 0.12 else TRANSPARENT_KEY
                elif mode == "paused":
                    col = mid_c if d < 0.2 else TRANSPARENT_KEY
                else:
                    level = max(0.0, (1.0 - d) * (0.35 + 0.25 * math.sin(now * 2.5 - d * 1.8)))
                    col = dim_c if level > 0.22 else TRANSPARENT_KEY
                px_bar.itemconfig(bcid, fill=col)

            # Typewriter floating speech bubble beside the orb
            if ui_state["full_msg"]:
                if ui_state["shown_chars"] < len(ui_state["full_msg"]) and now - ui_state["last_char_ts"] >= 0.018:
                    ui_state["shown_chars"] += 1
                    ui_state["last_char_ts"] = now
                    draw_speech_bubble(ui_state["full_msg"][: ui_state["shown_chars"]], mid_c)
                elif now >= ui_state["msg_hide_at"]:
                    ui_state["full_msg"] = ""
                    clear_ids("msg_ids")

            # Auto-expire floating diagram bubble
            if ui_state["diag_ids"] and now >= ui_state["diag_hide_at"]:
                clear_ids("diag_ids")

            # Animate AI cursor glide with slight arc + fading trail
            if cur_state["visible"]:
                if now >= cur_state["hide_at"]:
                    cur_state["visible"] = False
                    draw_cursor(0, 0, "#2DD4BF", "")
                else:
                    t = min(1.0, (now - cur_state["t0"]) / max(0.01, cur_state["dur"]))
                    e = _ease_out_cubic(t)
                    dx = cur_state["tx"] - cur_state["sx"]
                    dy = cur_state["ty"] - cur_state["sy"]
                    dist = math.hypot(dx, dy)
                    arc = min(26.0, dist * 0.08) * math.sin(math.pi * t)
                    nx = -dy / max(1.0, dist) if dist > 1 else 0.0
                    ny = dx / max(1.0, dist) if dist > 1 else 0.0
                    cur_state["x"] = cur_state["sx"] + dx * e + nx * arc
                    cur_state["y"] = cur_state["sy"] + dy * e + ny * arc
                    if t < 0.96 and dist > 24:
                        tcid = canvas.create_oval(
                            cur_state["x"] - 3, cur_state["y"] - 3,
                            cur_state["x"] + 3, cur_state["y"] + 3,
                            fill=cur_state["color"], outline="",
                        )
                        trail.append((now, 0.22, tcid))
                    draw_cursor(cur_state["x"], cur_state["y"], cur_state["color"], cur_state["label"])

            keep_t = []
            for t0, dur, tcid in trail:
                if now - t0 >= dur:
                    canvas.delete(tcid)
                else:
                    keep_t.append((t0, dur, tcid))
            trail[:] = keep_t

            keep_r = []
            for t0, dur, rx, ry, color, cid in ripples:
                t = (now - t0) / dur
                if t >= 1.0:
                    canvas.delete(cid)
                else:
                    rad = 6.0 + 30.0 * _ease_out_cubic(t)
                    canvas.itemconfig(cid, width=max(1, int(round(3 * (1.0 - t)))))
                    canvas.coords(cid, rx - rad, ry - rad, rx + rad, ry + rad)
                    keep_r.append((t0, dur, rx, ry, color, cid))
            ripples[:] = keep_r

            keep_m = []
            for exp, ids in marks:
                if now >= exp:
                    for cid in ids:
                        canvas.delete(cid)
                else:
                    keep_m.append((exp, ids))
            marks[:] = keep_m

            root.after(20, tick)

        root.after(20, tick)
        try:
            root.mainloop()
        except Exception:
            pass
