"""Persistent Python client for standalone compiled FastUIA.exe (zero PowerShell host!).
v1.0.0: Dedicated stdout reader thread + queue.Queue strict timeout + auto-respawn on hang/crash.
"""

from __future__ import annotations

import hashlib
import json
import os
import queue
import subprocess
import threading
from pathlib import Path
from typing import Any, Dict, List, Optional

ROOT = Path(__file__).parent
CS_FILE = ROOT / "FastUIA.cs"
EXE_FILE = ROOT / "FastUIA.exe"
HASH_FILE = ROOT / ".fastuia.sha256"
WORKER_PS1 = ROOT / "uia_worker.ps1"


def _ensure_compiled() -> Optional[Path]:
    """Compile FastUIA.cs with built-in csc.exe only when source hash changed."""
    if not CS_FILE.exists():
        return None
    digest = hashlib.sha256(CS_FILE.read_bytes()).hexdigest()
    if EXE_FILE.exists() and HASH_FILE.exists() and HASH_FILE.read_text().strip() == digest:
        return EXE_FILE

    windir = os.environ.get("WINDIR", r"C:\Windows")
    csc = Path(windir) / "Microsoft.NET" / "Framework64" / "v4.0.30319" / "csc.exe"
    wpf_dir = Path(windir) / "Microsoft.NET" / "Framework64" / "v4.0.30319" / "WPF"
    if not csc.exists():
        return None

    refs = [
        f"/r:{wpf_dir / 'UIAutomationClient.dll'}",
        f"/r:{wpf_dir / 'UIAutomationTypes.dll'}",
        f"/r:{wpf_dir / 'WindowsBase.dll'}",
    ]
    res = subprocess.run(
        [str(csc), "/nologo", "/optimize+", "/target:exe", f"/out:{EXE_FILE}", *refs, str(CS_FILE)],
        capture_output=True,
        text=True,
    )
    if res.returncode == 0 and EXE_FILE.exists():
        HASH_FILE.write_text(digest)
        return EXE_FILE
    return None


class UIAClient:
    def __init__(self, call_timeout_s: float = 2.5) -> None:
        self._proc: Optional[subprocess.Popen[str]] = None
        self._out_q: queue.Queue[Optional[str]] = queue.Queue()
        self._reader: Optional[threading.Thread] = None
        self._lock = threading.Lock()
        self._last_items: List[Dict[str, Any]] = []
        self._req_id = 0
        self.call_timeout_s = call_timeout_s
        self.engine = "uninitialized"

    def _drain_stdout(self, proc: subprocess.Popen[str], q: queue.Queue[Optional[str]]) -> None:
        try:
            assert proc.stdout is not None
            for line in proc.stdout:
                q.put(line)
        except Exception:
            pass
        finally:
            q.put(None)  # EOF sentinel

    def _kill_locked(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is not None:
            try:
                proc.kill()
                proc.wait(timeout=1.0)
            except Exception:
                pass
        self._out_q = queue.Queue()

    def _start_locked(self) -> None:
        if self._proc is not None and self._proc.poll() is None:
            return
        self._kill_locked()
        exe = _ensure_compiled()
        if exe is not None:
            cmd = [str(exe)]
        else:
            cmd = [
                "powershell", "-NoProfile", "-ExecutionPolicy", "Bypass",
                "-File", str(WORKER_PS1),
            ]
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            bufsize=1,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
        q: queue.Queue[Optional[str]] = queue.Queue()
        t = threading.Thread(target=self._drain_stdout, args=(proc, q), daemon=True)
        t.start()
        self._proc = proc
        self._out_q = q
        self._reader = t

        try:
            line = q.get(timeout=5.0)
        except queue.Empty:
            self._kill_locked()
            raise RuntimeError("UIA worker startup timed out")
        if not line:
            self._kill_locked()
            raise RuntimeError("UIA worker failed to start")
        try:
            info = json.loads(line)
            self.engine = str(info.get("engine", "unknown"))
        except Exception:
            self.engine = "unknown"

    def start(self) -> None:
        with self._lock:
            self._start_locked()

    def stop(self) -> None:
        with self._lock:
            proc = self._proc
            if proc is None:
                return
            try:
                if proc.poll() is None and proc.stdin:
                    proc.stdin.write('{"cmd":"quit"}\n')
                    proc.stdin.flush()
                    proc.wait(timeout=1.5)
            except Exception:
                pass
            finally:
                self._kill_locked()

    def _call(self, payload: Dict[str, Any], timeout_s: Optional[float] = None) -> Dict[str, Any]:
        to = self.call_timeout_s if timeout_s is None else timeout_s
        with self._lock:
            self._req_id += 1
            rid = self._req_id
            framed = dict(payload)
            framed["req_id"] = rid
            for attempt in range(2):
                try:
                    self._start_locked()
                    assert self._proc and self._proc.stdin
                    # Drain any stale EOF/junk left in queue
                    while not self._out_q.empty():
                        try:
                            self._out_q.get_nowait()
                        except queue.Empty:
                            break
                    self._proc.stdin.write(json.dumps(framed) + "\n")
                    self._proc.stdin.flush()
                    # Wait for matching req_id (discard stale/mismatched responses)
                    for _ in range(5):
                        line = self._out_q.get(timeout=to)
                        if line is None:
                            self._kill_locked()
                            if attempt == 0:
                                break
                            return {"ok": False, "error": "uia_worker_exited"}
                        resp = json.loads(line)
                        resp_rid = resp.get("req_id")
                        if resp_rid is None or resp_rid == rid:
                            return resp
                    else:
                        # Desynced pipe -> respawn
                        self._kill_locked()
                        if attempt == 0:
                            continue
                        return {"ok": False, "error": "uia_desync"}
                except queue.Empty:
                    self._kill_locked()
                    return {"ok": False, "error": "uia_timeout", "timeout_s": to}
                except (BrokenPipeError, OSError) as e:
                    self._kill_locked()
                    if attempt == 0:
                        continue
                    return {"ok": False, "error": f"uia_pipe_error: {e}"}
        return {"ok": False, "error": "uia_unavailable"}

    def windows(self) -> Dict[str, Any]:
        return self._call({"cmd": "windows"})

    def tree(self, max_items: int = 120, hwnd: int = 0, window: str = "") -> Dict[str, Any]:
        res = self._call({"cmd": "tree", "max": max_items, "hwnd": hwnd, "window": window})
        if res.get("ok"):
            self._last_items = res.get("items", [])
        return res

    def tree_text(self, max_items: int = 120, hwnd: int = 0, window: str = "") -> Dict[str, Any]:
        res = self.tree(max_items=max_items, hwnd=hwnd, window=window)
        if not res.get("ok"):
            return res
        gen = res.get("gen")
        lines = [f"WINDOW: {res.get('window', '')} ({res.get('count', 0)} controls)"]
        for it in res.get("items", []):
            pw = " [PW]" if it.get("password") else ""
            ref = it.get("ref") or (f"g{gen}:{it['id']}" if gen is not None else str(it.get("id")))
            lines.append(f"[{ref}] {it['type']}{pw} \"{it['name']}\" @ ({it['x']},{it['y']})")
        return {"ok": True, "gen": gen, "window": res.get("window", ""), "count": res.get("count", 0), "text": "\n".join(lines)}

    def find(self, name: str, exact: bool = False, hwnd: int = 0, window: str = "", elem_type: str = "") -> Dict[str, Any]:
        return self._call({"cmd": "find", "name": name, "exact": exact, "hwnd": hwnd, "window": window, "type": elem_type})

    def invoke(self, name: str, exact: bool = False, hwnd: int = 0, window: str = "", elem_type: str = "") -> Dict[str, Any]:
        return self._call({"cmd": "invoke", "name": name, "exact": exact, "hwnd": hwnd, "window": window, "type": elem_type})

    def invoke_id(self, elem_id: int | str) -> Dict[str, Any]:
        if isinstance(elem_id, str) and elem_id.startswith("g"):
            return self._call({"cmd": "invoke_id", "ref": elem_id})
        return self._call({"cmd": "invoke_id", "id": elem_id})

    def set_value(self, name: str, value: str, exact: bool = False, hwnd: int = 0, window: str = "", elem_type: str = "") -> Dict[str, Any]:
        return self._call({"cmd": "set_value", "name": name, "value": value, "exact": exact, "hwnd": hwnd, "window": window, "type": elem_type})

    def get_by_id(self, elem_id: int | str) -> Optional[Dict[str, Any]]:
        for it in self._last_items:
            if it.get("id") == elem_id or it.get("ref") == elem_id:
                return it
        return None
