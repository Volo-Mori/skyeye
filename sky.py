"""Thin CLI client for talking to the SkyEye v4 live desktop daemon (http://127.0.0.1:17777)."""

from __future__ import annotations

import argparse
import http.client
import json
import os
import sys
import urllib.parse
from pathlib import Path

HOST = "127.0.0.1"
PORT = 17777
BASE = f"http://{HOST}:{PORT}"
TOKEN_FILE = Path(os.environ.get("LOCALAPPDATA", str(Path.home()))) / "SkyEye" / "token"


def _load_token() -> str:
    try:
        return TOKEN_FILE.read_text(encoding="utf-8").strip()
    except Exception:
        return ""


class SkyClient:
    """Lightweight persistent HTTP/1.1 Keep-Alive client with single-retry reconnect."""

    def __init__(self, host: str = HOST, port: int = PORT, timeout: float = 20.0) -> None:
        self.host = host
        self.port = port
        self.timeout = timeout
        self._conn: http.client.HTTPConnection | None = None

    def _get_conn(self) -> http.client.HTTPConnection:
        if self._conn is None:
            self._conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
        return self._conn

    def close(self) -> None:
        if self._conn is not None:
            try:
                self._conn.close()
            except Exception:
                pass
            self._conn = None

    def request(self, method: str, path: str, payload: dict | None = None) -> dict:
        data = json.dumps(payload).encode("utf-8") if payload is not None else None
        headers = {"Connection": "keep-alive"}
        if data is not None:
            headers["Content-Type"] = "application/json"
            headers["Content-Length"] = str(len(data))
        tok = _load_token()
        if tok:
            headers["Authorization"] = f"Bearer {tok}"

        for attempt in range(2):
            try:
                conn = self._get_conn()
                conn.request(method, path, body=data, headers=headers)
                resp = conn.getresponse()
                raw = resp.read()
                if resp.getheader("Connection", "").lower() == "close":
                    self.close()
                return json.loads(raw.decode("utf-8"))
            except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError):
                self.close()
                if attempt == 0:
                    continue
                return {"ok": False, "error": "daemon disconnected"}
            except OSError as e:
                self.close()
                return {"ok": False, "error": f"daemon unreachable ({e}). Start it with: python daemon.py"}
        return {"ok": False, "error": "request failed"}


_CLIENT = SkyClient()


def _req(method: str, path: str, payload: dict | None = None) -> dict:
    return _CLIENT.request(method, path, payload)


def main() -> None:
    p = argparse.ArgumentParser(description="SkyEye v4 CLI client")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("status")
    sub.add_parser("windows", help="List visible top-level windows (hwnd, pid, title)")

    l = sub.add_parser("launch", help="Launch app (background SW_SHOWNOACTIVATE by default)")
    l.add_argument("app", help="Alias (chrome, brave, notepad, calc, explorer) or exe path")
    l.add_argument("args", nargs="*", help="Optional command-line args/URLs")
    l.add_argument("--fg", action="store_true", help="Bring to foreground instead of background")

    fo = sub.add_parser("focus", help="Focus/restore a window by title substring")
    fo.add_argument("title")

    cl = sub.add_parser("close", help="Cleanly close a window (WM_CLOSE) by title substring")
    cl.add_argument("title")

    u = sub.add_parser("ui", help="Dump window UIA controls (no screenshot)")
    u.add_argument("--max", type=int, default=120)
    u.add_argument("--window", default="", help="Window title substring")
    u.add_argument("--hwnd", type=int, default=0)
    u.add_argument("--json", action="store_true")

    f = sub.add_parser("snap")
    f.add_argument("--grid", action="store_true")
    f.add_argument("--diff", action="store_true")
    f.add_argument("--maxw", type=int, default=1280)

    r = sub.add_parser("run")
    r.add_argument("actions_json", nargs="?", default="", help="JSON array of actions, or pass --stdin")
    r.add_argument("--stdin", action="store_true", help="Read JSON array from stdin (avoids PowerShell quoting)")
    r.add_argument("--window", default="", help="Default window title substring for UIA ops")
    r.add_argument("--hwnd", type=int, default=0)
    r.add_argument("--after", action="store_true")
    r.add_argument("--diff", action="store_true", help="Compute visual diff after batch (adds settle wait)")
    r.add_argument("--grid", action="store_true")
    r.add_argument("--restore-cursor", action="store_true")

    h = sub.add_parser("highlight")
    h.add_argument("x", type=int)
    h.add_argument("y", type=int)
    h.add_argument("--w", type=int)
    h.add_argument("--h", type=int)
    h.add_argument("--label", default="")
    h.add_argument("--color", default="#00E5FF")
    h.add_argument("--duration", type=float, default=1.5)

    sy = sub.add_parser("say", help="Show a floating typewriter message beside the orb")
    sy.add_argument("text")

    dg = sub.add_parser("diagram", help="Sketch a floating step-flow diagram beside the orb")
    dg.add_argument("title")
    dg.add_argument("steps", nargs="+")
    dg.add_argument("--duration", type=float, default=7.0)

    sub.add_parser("pause")
    sub.add_parser("resume")
    sub.add_parser("stop")

    args = p.parse_args()
    if args.cmd == "status":
        res = _req("GET", "/status")
    elif args.cmd == "windows":
        res = _req("GET", "/windows")
    elif args.cmd == "launch":
        res = _req("POST", "/launch", {"app": args.app, "args": args.args, "background": not args.fg})
    elif args.cmd == "focus":
        res = _req("POST", "/act", {"actions": [{"op": "focus_window", "window": args.title}]})
    elif args.cmd == "close":
        res = _req("POST", "/act", {"actions": [{"op": "close_window", "window": args.title}]})
    elif args.cmd == "ui":
        fmt = "json" if args.json else "text"
        q = urllib.parse.urlencode({"max": args.max, "format": fmt, "hwnd": args.hwnd, "window": args.window})
        res = _req("GET", f"/ui?{q}")
        if res.get("ok") and not args.json:
            print(res.get("text", ""))
            return
    elif args.cmd == "snap":
        q = f"/frame?grid={int(args.grid)}&diff={int(args.diff)}&maxw={args.maxw}"
        res = _req("GET", q)
    elif args.cmd == "run":
        raw = sys.stdin.read() if args.stdin else args.actions_json
        actions = json.loads(raw.lstrip("\ufeff"))
        res = _req(
            "POST", "/act",
            {
                "actions": actions,
                "capture_after": args.after,
                "diff": args.diff,
                "grid": args.grid,
                "restore_cursor": args.restore_cursor,
                "window": args.window,
                "hwnd": args.hwnd,
            },
        )
    elif args.cmd == "highlight":
        body = {"x": args.x, "y": args.y, "label": args.label, "color": args.color, "duration": args.duration}
        if args.w is not None and args.h is not None:
            body["w"] = args.w
            body["h"] = args.h
        res = _req("POST", "/highlight", body)
    elif args.cmd == "say":
        res = _req("POST", "/say", {"text": args.text})
    elif args.cmd == "diagram":
        res = _req("POST", "/diagram", {"title": args.title, "steps": args.steps, "duration": args.duration})
    elif args.cmd == "pause":
        res = _req("POST", "/pause", {"reason": "cli"})
    elif args.cmd == "resume":
        res = _req("POST", "/resume", {})
    elif args.cmd == "stop":
        res = _req("POST", "/stop", {})
    else:
        res = {"ok": False, "error": "unknown cmd"}

    print(json.dumps(res, indent=2))
    sys.exit(0 if res.get("ok") else 1)


if __name__ == "__main__":
    main()
