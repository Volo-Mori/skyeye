"""Persistent HTTP/1.1 Keep-Alive bridge to the SkyEye v1.0.0 daemon.

Does NOT modify core SkyEye files — imports SkyClient directly from the parent dir.
"""

from __future__ import annotations

import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Dict, List, Optional

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from sky import SkyClient  # noqa: E402

DAEMON_SCRIPT = ROOT / "daemon.py"
RUST_CANDIDATES = (
    ROOT / "skyeye-rs" / "target" / "release" / "skyeye.exe",
    ROOT / "skyeye.exe",
)
DETACHED_FLAGS = (
    subprocess.DETACHED_PROCESS
    | subprocess.CREATE_NEW_PROCESS_GROUP
    | 0x01000000  # CREATE_BREAKAWAY_FROM_JOB
)


class SkyEyeBridge:
    """Thread-safe persistent client for SkyEye v1.0.0 (http://127.0.0.1:17777)."""

    def __init__(self, timeout: float = 15.0) -> None:
        self._client = SkyClient(timeout=timeout)
        self._lock = threading.Lock()
        self._last_ui_window: str = ""
        self._last_ui_map: Dict[str, Dict[str, Any]] = {}  # semantic key -> node dict
        self._has_ui_snapshot: bool = False
        self._daemon_proc: Optional[subprocess.Popen[bytes]] = None

    def status(self) -> Dict[str, Any]:
        with self._lock:
            return self._client.request("GET", "/status")

    def is_running(self) -> bool:
        st = self.status()
        return bool(st.get("ok"))

    def ensure_daemon(self, wait_seconds: float = 6.0, overlay: bool = True) -> Dict[str, Any]:
        """Ensure SkyEye v1.0.0 daemon is running; launch it detached if unreachable."""
        st = self.status()
        if st.get("ok"):
            return st

        cmd = [sys.executable, str(DAEMON_SCRIPT)]
        if os.environ.get("SKYEYE_USE_PYTHON") != "1":
            for cand in RUST_CANDIDATES:
                if cand.exists():
                    cmd = [str(cand)]
                    break
        if not overlay:
            cmd.append("--no-overlay")

        try:
            self._daemon_proc = subprocess.Popen(
                cmd,
                cwd=str(ROOT),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                creationflags=DETACHED_FLAGS,
                close_fds=True,
            )
        except Exception:
            # Fallback if CREATE_BREAKAWAY_FROM_JOB is disallowed by parent job object
            self._daemon_proc = subprocess.Popen(
                cmd,
                cwd=str(ROOT),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                creationflags=subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP,
                close_fds=True,
            )

        deadline = time.monotonic() + wait_seconds
        while time.monotonic() < deadline:
            st = self.status()
            if st.get("ok"):
                return st
            time.sleep(0.1)
        return {"ok": False, "error": f"SkyEye daemon did not start within {wait_seconds:.1f}s"}

    def windows(self) -> Dict[str, Any]:
        self.ensure_daemon()
        with self._lock:
            return self._client.request("GET", "/windows")

    def ui(self, max_nodes: int = 60, window: str = "", hwnd: int = 0, diff_only: bool = False) -> Dict[str, Any]:
        self.ensure_daemon()
        from urllib.parse import urlencode

        q = urlencode({"max": int(max_nodes), "format": "json", "hwnd": int(hwnd), "window": window})
        with self._lock:
            res = self._client.request("GET", f"/ui?{q}")
        if not res.get("ok"):
            return res

        win_name = str(res.get("window", ""))
        gen = res.get("gen")
        items = res.get("items", [])

        # Build compact semantic map so diffs stay stable across gen increments
        cur_map: Dict[str, Dict[str, Any]] = {}
        seen_keys: Dict[str, int] = {}
        full_lines = [f"WINDOW: {win_name} ({res.get('count', len(items))} controls, gen=g{gen})"]
        for it in items:
            pw = " [PW]" if it.get("password") else ""
            ref = it.get("ref") or (f"g{gen}:{it['id']}" if gen is not None else str(it.get("id")))
            full_lines.append(f"[{ref}] {it['type']}{pw} \"{it['name']}\" @ ({it['x']},{it['y']})")
            base_k = f"{it['type']}|{it['name']}"
            occ = seen_keys.get(base_k, 0)
            seen_keys[base_k] = occ + 1
            key = f"{base_k}#{occ}"
            cur_map[key] = {"ref": ref, "type": it["type"], "name": it["name"], "x": it["x"], "y": it["y"], "pw": bool(it.get("password"))}

        prev_win = self._last_ui_window
        prev_map = self._last_ui_map
        had_snap = self._has_ui_snapshot
        self._last_ui_window = win_name
        self._last_ui_map = cur_map
        self._has_ui_snapshot = True

        if diff_only and had_snap and prev_win == win_name:
            delta_lines = [f"UI_DIFF: {win_name} (gen=g{gen})"]
            unchanged = 0
            for k, cur in cur_map.items():
                pw = " [PW]" if cur["pw"] else ""
                if k not in prev_map:
                    delta_lines.append(f"+ [{cur['ref']}] {cur['type']}{pw} \"{cur['name']}\" @ ({cur['x']},{cur['y']})")
                else:
                    old = prev_map[k]
                    if (old["x"], old["y"]) != (cur["x"], cur["y"]):
                        delta_lines.append(f"~ [{cur['ref']}] {cur['type']}{pw} \"{cur['name']}\" @ ({cur['x']},{cur['y']}) (was {old['x']},{old['y']})")
                    else:
                        unchanged += 1
            for k, old in prev_map.items():
                if k not in cur_map:
                    delta_lines.append(f"- [{old['ref']}] {old['type']} \"{old['name']}\"")
            delta_lines.append(f"unchanged: {unchanged}")
            return {
                "ok": True,
                "diff": True,
                "gen": gen,
                "window": win_name,
                "unchanged_count": unchanged,
                "count": len(items),
                "text": "\n".join(delta_lines),
            }

        return {
            "ok": True,
            "diff": False,
            "gen": gen,
            "window": win_name,
            "count": len(items),
            "text": "\n".join(full_lines),
        }

    def act(
        self,
        steps: List[Dict[str, Any]],
        diff: bool = False,
        window: str = "",
        hwnd: int = 0,
        restore_cursor: bool = False,
    ) -> Dict[str, Any]:
        self.ensure_daemon()
        payload = {
            "actions": steps,
            "diff": bool(diff),
            "window": window,
            "hwnd": int(hwnd),
            "restore_cursor": bool(restore_cursor),
        }
        with self._lock:
            return self._client.request("POST", "/act", payload)

    def frame(self, maxw: int = 1280, quality: int = 75) -> Dict[str, Any]:
        self.ensure_daemon()
        with self._lock:
            return self._client.request("GET", f"/frame?maxw={int(maxw)}&q={int(quality)}")

    def launch(self, app: str, args: Optional[List[str]] = None, background: bool = False) -> Dict[str, Any]:
        self.ensure_daemon()
        payload = {"app": app, "args": args or [], "background": bool(background)}
        with self._lock:
            return self._client.request("POST", "/launch", payload)

    def focus(self, title: str) -> Dict[str, Any]:
        return self.act([{"op": "focus_window", "window": title}], diff=False)

    def close_window(self, title: str) -> Dict[str, Any]:
        return self.act([{"op": "close_window", "window": title}], diff=False)

    def stop_daemon(self) -> Dict[str, Any]:
        with self._lock:
            res = self._client.request("POST", "/stop", {})
            proc = self._daemon_proc
            self._daemon_proc = None
        if proc is not None:
            try:
                proc.wait(timeout=4.0)
            except Exception:
                try:
                    proc.kill()
                    proc.wait(timeout=2.0)
                except Exception:
                    pass
        return res

    def close(self) -> None:
        with self._lock:
            self._client.close()
