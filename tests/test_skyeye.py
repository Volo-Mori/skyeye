"""Automated integration test suite for SkyEye."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASE = "http://127.0.0.1:17777"
TOKEN_FILE = Path(os.environ.get("LOCALAPPDATA", str(Path.home()))) / "SkyEye" / "token"


def _load_token() -> str:
    try:
        return TOKEN_FILE.read_text(encoding="utf-8").strip()
    except Exception:
        return ""


def _req(method: str, path: str, payload: dict | None = None, use_auth: bool = True) -> dict:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {}
    if data is not None:
        headers["Content-Type"] = "application/json"
    if use_auth:
        tok = _load_token()
        if tok:
            headers["Authorization"] = f"Bearer {tok}"
    req = urllib.request.Request(f"{BASE}{path}", data=data, method=method, headers=headers)
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))


class SkyEyeV10Tests(unittest.TestCase):
    proc: subprocess.Popen | None = None
    _ui_file = TOKEN_FILE.parent / "ui.json"
    _had_ui_file: bool = False
    _orig_ui_raw: str | None = None

    @classmethod
    def setUpClass(cls) -> None:
        cls._had_ui_file = cls._ui_file.exists()
        cls._orig_ui_raw = cls._ui_file.read_text(encoding="utf-8") if cls._had_ui_file else None
        bin_override = os.environ.get("SKYEYE_BIN")
        cmd = [bin_override, "--no-overlay"] if bin_override else [sys.executable, str(ROOT / "daemon.py"), "--no-overlay"]
        cls.proc = subprocess.Popen(
            cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            try:
                st = _req("GET", "/status", use_auth=False)
                if st.get("ok") and st.get("screen", [0, 0])[0] > 0:
                    break
            except Exception:
                time.sleep(0.1)
        else:
            raise RuntimeError("SkyEye daemon failed to start in time")

    @classmethod
    def tearDownClass(cls) -> None:
        try:
            _req("POST", "/stop", {})
        except Exception:
            pass
        if cls.proc:
            try:
                cls.proc.wait(timeout=4.0)
            except Exception:
                cls.proc.kill()
        if cls._had_ui_file and cls._orig_ui_raw is not None:
            cls._ui_file.parent.mkdir(parents=True, exist_ok=True)
            cls._ui_file.write_text(cls._orig_ui_raw, encoding="utf-8")
        elif not cls._had_ui_file and cls._ui_file.exists():
            try:
                cls._ui_file.unlink()
            except Exception:
                pass

    def test_status_and_live_screen(self) -> None:
        _req("GET", "/status", use_auth=False)  # warm socket
        t0 = time.perf_counter()
        st = _req("GET", "/status", use_auth=False)
        elapsed_ms = (time.perf_counter() - t0) * 1000
        self.assertTrue(st["ok"])
        self.assertEqual(st.get("capture_mode"), "on_demand")
        self.assertGreater(st["screen"][0], 0)
        self.assertGreater(st["screen"][1], 0)
        self.assertLess(elapsed_ms, 20.0)

    def test_stale_click_id_fails_fast(self) -> None:
        r = _req("POST", "/act", {"actions": [{"op": "click_id", "id": "g0:999"}]})
        self.assertTrue(r["ok"])
        self.assertEqual(r["executed"], 0)
        self.assertFalse(r["results"][0]["ok"])
        self.assertEqual(r["results"][0]["error"], "stale_element")

    def test_concurrent_uia_requests(self) -> None:
        import concurrent.futures
        def hit(path: str) -> dict:
            return _req("GET", path)
        paths = ["/windows", "/ui?max=15&format=json", "/windows", "/ui?max=15&format=json"]
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:
            results = list(ex.map(hit, paths))
        self.assertTrue(all(r.get("ok") for r in results))
        self.assertIn("windows", results[0])
        self.assertIn("items", results[1])
        self.assertIn("windows", results[2])
        self.assertIn("items", results[3])

    def test_windows_listing(self) -> None:
        wl = _req("GET", "/windows")
        self.assertTrue(wl["ok"])
        self.assertGreater(wl["count"], 0)
        self.assertIn("hwnd", wl["windows"][0])
        self.assertIn("title", wl["windows"][0])
        self.assertIn("elevated", wl["windows"][0])
        self.assertIsInstance(wl["windows"][0]["elevated"], bool)

    def test_is_window_elevated_self_and_mocked_uipi(self) -> None:
        sys.path.insert(0, str(ROOT))
        import win32_io as wio
        import ctypes
        self.assertFalse(wio.is_window_elevated(0))
        # Current process console/desktop check if non-elevated
        hwnd = ctypes.windll.kernel32.GetConsoleWindow()
        if hwnd and not wio.SELF_ELEVATED:
            self.assertFalse(wio.is_window_elevated(hwnd))

    def test_http11_keepalive_and_fast_noop(self) -> None:
        import http.client
        tok = _load_token()
        conn = http.client.HTTPConnection("127.0.0.1", 17777, timeout=5.0)
        try:
            body = json.dumps({"actions": [{"op": "sleep", "ms": 0}]}).encode("utf-8")
            headers = {
                "Content-Type": "application/json",
                "Content-Length": str(len(body)),
                "Authorization": f"Bearer {tok}",
                "Connection": "keep-alive",
            }
            # Warm once
            conn.request("POST", "/act", body=body, headers=headers)
            resp = conn.getresponse()
            resp.read()
            self.assertEqual(resp.status, 200)
            self.assertNotEqual(resp.getheader("Connection", "").lower(), "close")
            first_sock = conn.sock

            times = []
            for _ in range(5):
                t0 = time.perf_counter()
                conn.request("POST", "/act", body=body, headers=headers)
                resp = conn.getresponse()
                data = json.loads(resp.read().decode("utf-8"))
                times.append((time.perf_counter() - t0) * 1000)
                self.assertTrue(data["ok"])
                self.assertIs(conn.sock, first_sock)
            avg_ms = sum(times) / len(times)
            self.assertLess(avg_ms, 6.0)
        finally:
            conn.close()

    def test_say_endpoint_and_op(self) -> None:
        r1 = _req("POST", "/say", {"text": "Task done, sir."})
        self.assertTrue(r1["ok"])
        r2 = _req("POST", "/act", {"actions": [{"op": "say", "text": "Hello from tests"}]})
        self.assertTrue(r2["ok"])
        self.assertEqual(r2["executed"], 1)
        self.assertIn("total_ms", r2)
        self.assertIn("ms", r2["results"][0])

    def test_act_noop_is_fast_without_diff(self) -> None:
        _req("POST", "/act", {"actions": [{"op": "sleep", "ms": 0}]})  # warm socket
        t0 = time.perf_counter()
        r = _req("POST", "/act", {"actions": [{"op": "sleep", "ms": 0}]})
        elapsed_ms = (time.perf_counter() - t0) * 1000
        self.assertTrue(r["ok"])
        self.assertLess(elapsed_ms, 30.0)

    def test_pause_resume_safety_gate(self) -> None:
        _req("POST", "/pause", {"reason": "test"})
        blocked = _req("POST", "/act", {"actions": [{"op": "sleep", "ms": 1}]})
        self.assertFalse(blocked["ok"])
        self.assertTrue(blocked.get("paused"))
        _req("POST", "/resume", {})
        ok = _req("POST", "/act", {"actions": [{"op": "sleep", "ms": 5}]})
        self.assertTrue(ok["ok"])
        self.assertEqual(ok["executed"], 1)

    def test_csrf_origin_blocked(self) -> None:
        req = urllib.request.Request(
            f"{BASE}/status",
            headers={"Origin": "https://evil.example"},
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            urllib.request.urlopen(req, timeout=5)
        try:
            self.assertEqual(ctx.exception.code, 403)
        finally:
            ctx.exception.close()

    def test_bearer_auth_required(self) -> None:
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            _req("POST", "/act", {"actions": [{"op": "sleep", "ms": 0}]}, use_auth=False)
        try:
            self.assertEqual(ctx.exception.code, 401)
        finally:
            ctx.exception.close()

    def test_hotkey_list_and_invalid_keep_socket_alive(self) -> None:
        import http.client
        tok = _load_token()
        conn = http.client.HTTPConnection("127.0.0.1", 17777, timeout=5.0)
        try:
            def post(payload: dict) -> dict:
                body = json.dumps(payload).encode("utf-8")
                headers = {
                    "Content-Type": "application/json",
                    "Content-Length": str(len(body)),
                    "Authorization": f"Bearer {tok}",
                    "Connection": "keep-alive",
                }
                conn.request("POST", "/act", body=body, headers=headers)
                resp = conn.getresponse()
                data = json.loads(resp.read().decode("utf-8"))
                self.assertEqual(resp.status, 200)
                return data

            # Valid list hotkey (harmless modifier-less/no-op key) & keep socket open
            r1 = post({"actions": [{"op": "hotkey", "keys": ["shift"]}]})
            self.assertTrue(r1["ok"])
            self.assertTrue(r1["results"][0]["ok"])
            self.assertEqual(r1["results"][0]["keys"], "shift")
            first_sock = conn.sock

            # Invalid hotkey must NOT disconnect Keep-Alive socket
            r2 = post({"actions": [{"op": "hotkey", "keys": ["not_a_real_key_xyz"]}]})
            self.assertTrue(r2["ok"])
            self.assertFalse(r2["results"][0]["ok"])
            self.assertIn("error", r2["results"][0])
            self.assertIs(conn.sock, first_sock)

            # String combo field also supported cleanly
            r3 = post({"actions": [{"op": "hotkey", "combo": "shift"}]})
            self.assertTrue(r3["ok"])
            self.assertTrue(r3["results"][0]["ok"])
            self.assertIs(conn.sock, first_sock)
        finally:
            conn.close()

    def test_windows_filters_fastuia_and_own_tk(self) -> None:
        wl = _req("GET", "/windows")
        self.assertTrue(wl["ok"])
        daemon_pid = self.proc.pid if self.proc else -1
        for w in wl["windows"]:
            title_l = str(w.get("title", "")).lower()
            self.assertNotIn("fastuia.exe", title_l, f"FastUIA console window leaked: {w}")
            if int(w.get("pid", 0)) == daemon_pid:
                self.assertNotEqual(title_l.strip(), "tk", f"Daemon tk window leaked: {w}")

    def test_ui_text_shows_gen_scoped_refs(self) -> None:
        res = _req("GET", "/ui?max=10&format=text")
        self.assertTrue(res["ok"])
        self.assertIn("gen", res)
        text = res.get("text", "")
        if res.get("count", 0) > 0:
            self.assertRegex(text, rf"\[g{res['gen']}:\d+\]")

    def test_cold_ui_skips_own_tk_window(self) -> None:
        res = _req("GET", "/ui?max=15&format=text")
        self.assertTrue(res["ok"])
        self.assertNotEqual(str(res.get("window", "")).strip().lower(), "tk")

    def test_wait_settle_completes_fast(self) -> None:
        r = _req("POST", "/act", {"actions": [{"op": "wait_settle", "timeout_ms": 600, "quiet_ms": 60}]})
        self.assertTrue(r["ok"])
        self.assertEqual(r["executed"], 1)
        step = r["results"][0]
        self.assertTrue(step["ok"])
        self.assertTrue(step["settled"])
        self.assertLess(step["elapsed_ms"], 250.0)

    def test_overlay_get_and_live_switching(self) -> None:
        if not os.environ.get("SKYEYE_BIN"):
            self.skipTest("/overlay endpoint requires Rust skyeye.exe v2.1.0+")
        ui_file = TOKEN_FILE.parent / "ui.json"
        had_ui_file = ui_file.exists()
        orig_raw = ui_file.read_text(encoding="utf-8") if had_ui_file else None

        try:
            g = _req("GET", "/overlay")
            self.assertTrue(g["ok"])
            self.assertIn("config", g)
            for s in ("jarvis", "arc", "ring", "orb", "off"):
                self.assertIn(s, g["styles"])
            for th in ("cyber", "crimson", "amber", "emerald", "violet", "mono"):
                self.assertIn(th, g["themes"])

            p1 = _req(
                "POST",
                "/overlay",
                {
                    "style": "arc",
                    "theme": "crimson",
                    "accent": "#11aabb",
                    "position": "top-left",
                    "scale": 1.25,
                    "opacity": 0.75,
                },
            )
            self.assertTrue(p1["ok"])
            cfg1 = p1["config"]
            self.assertEqual(cfg1["style"], "arc")
            self.assertEqual(cfg1["theme"], "crimson")
            self.assertEqual(cfg1["accent"], "#11AABB")
            self.assertEqual(cfg1["position"], "top-left")
            self.assertAlmostEqual(cfg1["scale"], 1.25, places=3)
            self.assertAlmostEqual(cfg1["opacity"], 0.75, places=3)

            # Verify persisted to ui.json and reflected by GET /overlay
            self.assertTrue(ui_file.exists())
            saved = json.loads(ui_file.read_text(encoding="utf-8"))
            self.assertEqual(saved["style"], "arc")
            self.assertEqual(saved["accent"], "#11AABB")

            # Switching theme without accent clears custom accent
            p2 = _req("POST", "/overlay", {"theme": "emerald", "style": "orb"})
            self.assertTrue(p2["ok"])
            self.assertEqual(p2["config"]["theme"], "emerald")
            self.assertEqual(p2["config"]["style"], "orb")
            self.assertIsNone(p2["config"]["accent"])

            # Invalid style returns HTTP 400
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                _req("POST", "/overlay", {"style": "nope"})
            try:
                self.assertEqual(ctx.exception.code, 400)
            finally:
                ctx.exception.close()
        finally:
            if had_ui_file and orig_raw is not None:
                try:
                    orig_cfg = json.loads(orig_raw)
                    _req("POST", "/overlay", orig_cfg)
                except Exception:
                    ui_file.write_text(orig_raw, encoding="utf-8")
            else:
                _req(
                    "POST",
                    "/overlay",
                    {
                        "style": "jarvis",
                        "theme": "cyber",
                        "accent": None,
                        "position": "bottom-right",
                        "scale": 1.0,
                        "opacity": 1.0,
                    },
                )


if __name__ == "__main__":
    unittest.main(verbosity=2)
