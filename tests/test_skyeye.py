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
        if bin_override:
            _req("POST", "/overlay", {"physical_takeover": False})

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
            self.skipTest("/overlay endpoint requires Rust skyeye.exe v2.2.0+")
        ui_file = TOKEN_FILE.parent / "ui.json"

        g = _req("GET", "/overlay")
        self.assertTrue(g["ok"])
        self.assertIn("config", g)
        for s in ("jarvis", "arc", "ring", "orb", "radar", "matrix", "waveform", "off"):
            self.assertIn(s, g["styles"])
        for th in ("cyber", "crimson", "amber", "emerald", "violet", "mono"):
            self.assertIn(th, g["themes"])
        for rp in ("theme", "combat", "stealth", "overdrive", "rainbow"):
            self.assertIn(rp, g["reactive_presets"])

        p1 = _req(
            "POST",
            "/overlay",
            {
                "style": "radar",
                "theme": "crimson",
                "reactive_preset": "combat",
                "accent": "#11aabb",
                "state_colors": {"idle": "#00a8ff", "acting": "#ff2442"},
                "position": "top-center",
                "margin_x": 40,
                "margin_y": 32,
                "scale": 1.25,
                "opacity": 0.75,
                "idle_dim": 0.5,
                "fps": 60,
                "speed": 1.6,
                "glow": 1.4,
                "breathing": False,
                "show_ticks": False,
                "show_bar": False,
                "rgb_cycle": False,
                "action_flash": True,
                "save_preset": "TestCombat",
            },
        )
        self.assertTrue(p1["ok"])
        cfg1 = p1["config"]
        self.assertEqual(cfg1["style"], "radar")
        self.assertEqual(cfg1["reactive_preset"], "combat")
        self.assertEqual(cfg1["accent"], "#11AABB")
        self.assertEqual(cfg1["state_colors"]["idle"], "#00A8FF")
        self.assertEqual(cfg1["state_colors"]["acting"], "#FF2442")
        self.assertEqual(cfg1["position"], "top-center")
        self.assertEqual(cfg1["margin_x"], 40)
        self.assertEqual(cfg1["fps"], 60)
        self.assertIn("TestCombat", cfg1["presets"])

        # Verify persisted to ui.json
        self.assertTrue(ui_file.exists())
        saved = json.loads(ui_file.read_text(encoding="utf-8"))
        self.assertEqual(saved["style"], "radar")
        self.assertEqual(saved["state_colors"]["acting"], "#FF2442")

        # Switching theme without accent clears custom accent; delete test preset
        p2 = _req(
            "POST",
            "/overlay",
            {"theme": "emerald", "style": "waveform", "delete_preset": "TestCombat"},
        )
        self.assertTrue(p2["ok"])
        self.assertEqual(p2["config"]["theme"], "emerald")
        self.assertEqual(p2["config"]["style"], "waveform")
        self.assertIsNone(p2["config"]["accent"])
        self.assertNotIn("TestCombat", p2["config"]["presets"])

        # Preview endpoint works
        pv = _req("POST", "/overlay/preview", {"state": "acting", "duration_ms": 500})
        self.assertTrue(pv["ok"])
        self.assertEqual(pv["state"], "acting")

        # Studio HTML served cleanly
        with urllib.request.urlopen(f"{BASE}/studio", timeout=5) as resp:
            html = resp.read().decode("utf-8")
            self.assertEqual(resp.status, 200)
            self.assertIn("SkyEye Cockpit Studio", html)

        # Invalid style returns HTTP 400
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            _req("POST", "/overlay", {"style": "nope"})
        try:
            self.assertEqual(ctx.exception.code, 400)
        finally:
            ctx.exception.close()

    def test_overlay_origin_csrf_matrix(self) -> None:
        if not os.environ.get("SKYEYE_BIN"):
            self.skipTest("v2.2.0 /overlay CSRF matrix requires Rust skyeye.exe")
        tok = _load_token()

        # 1. Cross-origin https://evil.com blocked with 403 on /overlay
        req_evil = urllib.request.Request(
            f"{BASE}/overlay",
            headers={"Origin": "https://evil.com", "Authorization": f"Bearer {tok}"},
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            urllib.request.urlopen(req_evil, timeout=5)
        try:
            self.assertEqual(ctx.exception.code, 403)
        finally:
            ctx.exception.close()

        # 2. Exact Studio Origin allowed on /overlay ONLY with valid Bearer token
        req_studio = urllib.request.Request(
            f"{BASE}/overlay",
            headers={
                "Origin": BASE,
                "Sec-Fetch-Site": "same-origin",
                "Authorization": f"Bearer {tok}",
            },
        )
        with urllib.request.urlopen(req_studio, timeout=5) as resp:
            data = json.loads(resp.read().decode("utf-8"))
            self.assertTrue(data["ok"])

        # 3. Exact Studio Origin WITHOUT Bearer still returns 401 on /overlay
        req_noauth = urllib.request.Request(
            f"{BASE}/overlay",
            headers={"Origin": BASE, "Sec-Fetch-Site": "same-origin"},
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx2:
            urllib.request.urlopen(req_noauth, timeout=5)
        try:
            self.assertEqual(ctx2.exception.code, 401)
        finally:
            ctx2.exception.close()

        # 4. /act STILL rejects even http://127.0.0.1:17777 Origin with 403
        req_act = urllib.request.Request(
            f"{BASE}/act",
            data=json.dumps({"actions": [{"op": "sleep", "ms": 0}]}).encode("utf-8"),
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Origin": BASE,
                "Sec-Fetch-Site": "same-origin",
                "Authorization": f"Bearer {tok}",
            },
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx3:
            urllib.request.urlopen(req_act, timeout=5)
        try:
            self.assertEqual(ctx3.exception.code, 403)
        finally:
            ctx3.exception.close()

    def test_annotate_guide_loop_guard_journal_and_doctor(self) -> None:
        bin_override = os.environ.get("SKYEYE_BIN")
        if not bin_override:
            self.skipTest("v2.3.0 endpoints and CLI require Rust skyeye.exe")

        # 1. POST /annotate
        ann = _req(
            "POST",
            "/annotate",
            {"x": 40, "y": 40, "w": 120, "h": 44, "label": "Test Box", "color": "#22D3EE", "duration_ms": 250},
        )
        self.assertTrue(ann["ok"])
        self.assertGreaterEqual(ann["id"], 1)

        # 2. Guide / dry_run policy mode does not inject input and returns dry_run=True
        guide_res = _req(
            "POST",
            "/act",
            {
                "policy_mode": "guide",
                "actions": [{"op": "click", "x": 60, "y": 60}],
            },
        )
        self.assertTrue(guide_res["ok"])
        self.assertEqual(guide_res["executed"], 1)
        self.assertTrue(guide_res["results"][0].get("dry_run"))
        self.assertEqual(guide_res["results"][0].get("policy_mode"), "guide")

        # 3. Loop guard triggers on 3rd consecutive identical no-op-delta hotkey within 10s
        lg1 = _req("POST", "/act", {"actions": [{"op": "hotkey", "keys": ["shift"]}]})
        self.assertTrue(lg1["ok"])
        lg2 = _req("POST", "/act", {"actions": [{"op": "hotkey", "keys": ["shift"]}]})
        self.assertTrue(lg2["ok"])
        lg3 = _req("POST", "/act", {"actions": [{"op": "hotkey", "keys": ["shift"]}]})
        self.assertFalse(lg3["ok"])
        self.assertTrue(lg3.get("loop_guard_triggered"))

        # 4. GET /journal returns recent entries (including same-origin Studio check)
        j = _req("GET", "/journal?limit=10")
        self.assertTrue(j["ok"])
        self.assertGreater(j["count"], 0)
        self.assertIn("ts", j["entries"][0])
        self.assertIn("op", j["entries"][0])

        # 5. skyeye.exe doctor --json
        proc = subprocess.run(
            [bin_override, "doctor", "--json"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"doctor failed: {proc.stderr} {proc.stdout}")
        doc = json.loads(proc.stdout)
        self.assertTrue(doc["ok"])
        self.assertTrue(doc["uia_com"])
        self.assertTrue(doc["bitblt_capture"])
        self.assertIn("port_17777", doc)

    def test_v24_hud_cards_never_ask_and_physics_config(self) -> None:
        bin_override = os.environ.get("SKYEYE_BIN")
        if not bin_override:
            self.skipTest("v2.4.0 endpoints require Rust skyeye.exe")

        # 1. Zero-approval defaults in /status & /overlay
        st = _req("GET", "/status")
        self.assertIn("never_ask_approval", st)
        self.assertTrue(st["never_ask_approval"])
        self.assertEqual(st["policy_mode"], "auto")
        self.assertFalse(st["confirm_high_impact"])

        # 2. Physics + free_move clamping and flick validation
        ov = _req(
            "POST",
            "/overlay",
            {
                "free_move": True,
                "pos_x": 240,
                "pos_y": 140,
                "physics": True,
                "bounciness": 9.0,
                "friction": 0.1,
                "gravity": 5.0,
                "flick": [120.0, -80.0],
                "never_ask_approval": True,
            },
        )
        self.assertTrue(ov["ok"])
        cfg = ov["config"]
        self.assertTrue(cfg["free_move"])
        self.assertEqual(cfg["pos_x"], 240)
        self.assertEqual(cfg["pos_y"], 140)
        self.assertAlmostEqual(cfg["bounciness"], 0.95, places=3)
        self.assertAlmostEqual(cfg["friction"], 0.92, places=3)
        self.assertAlmostEqual(cfg["gravity"], 2.0, places=3)
        self.assertTrue(cfg["never_ask_approval"])

        # 3. never_ask_approval=True bypasses Confirm Pill even if policy_mode="confirm"
        bypass = _req(
            "POST",
            "/act",
            {"policy_mode": "confirm", "actions": [{"op": "sleep", "ms": 0}]},
        )
        self.assertTrue(bypass["ok"])
        self.assertEqual(bypass["executed"], 1)

        # 4. POST /hud text + diagram + GET /hud + clear
        h_text = _req(
            "POST",
            "/hud",
            {
                "mode": "text",
                "title": "Test Typewriter",
                "text": "Hello from SkyEye v2.4.0 floating HUD card.",
                "duration_ms": 4000,
                "typewriter": True,
            },
        )
        self.assertTrue(h_text["ok"])
        self.assertEqual(h_text["card"]["mode"], "text")

        h_diag = _req(
            "POST",
            "/hud",
            {
                "mode": "diagram",
                "title": "Pipeline",
                "diagram": "User -> SkyEye -> Win32 UIA -> Notepad",
                "duration_ms": 4000,
            },
        )
        self.assertTrue(h_diag["ok"])
        self.assertEqual(h_diag["card"]["mode"], "diagram")
        self.assertGreaterEqual(len(h_diag["card"]["nodes"]), 4)
        self.assertGreaterEqual(len(h_diag["card"]["edges"]), 3)

        feed = _req("GET", "/hud")
        self.assertTrue(feed["ok"])
        self.assertGreaterEqual(feed["count"], 2)

        # Cross-origin /hud must return 403
        tok = _load_token()
        bad = urllib.request.Request(
            f"{BASE}/hud",
            method="GET",
            headers={"Origin": "https://evil.com", "Authorization": f"Bearer {tok}"},
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx_evil:
            urllib.request.urlopen(bad, timeout=5)
        try:
            self.assertEqual(ctx_evil.exception.code, 403)
        finally:
            ctx_evil.exception.close()

        h_clr = _req("POST", "/hud", {"mode": "clear"})
        self.assertTrue(h_clr["ok"])

    def test_v30_wait_xray_macro_events_and_updater(self) -> None:
        bin_override = os.environ.get("SKYEYE_BIN")
        if not bin_override:
            self.skipTest("v3.0.0 endpoints require Rust skyeye.exe")

        # 1. Version & X-Ray toggle
        st = _req("GET", "/status")
        self.assertEqual(st.get("version"), "3.0.0")
        self.assertTrue(st["never_ask_approval"])
        xr1 = _req("POST", "/xray", {"enabled": True})
        self.assertTrue(xr1["ok"])
        self.assertTrue(xr1["enabled"])
        xr_get = _req("GET", "/xray")
        self.assertTrue(xr_get["enabled"])
        xr0 = _req("POST", "/xray", {"enabled": False})
        self.assertFalse(xr0["enabled"])

        # 2. Event-driven wait_for_window & wait_for_ui
        wins = _req("GET", "/windows")["windows"]
        self.assertGreater(len(wins), 0)
        live_title = wins[0]["title"][:24]
        w_ok = _req(
            "POST",
            "/act",
            {"actions": [{"op": "wait_for_window", "title": live_title, "timeout_ms": 1200}]},
        )
        self.assertTrue(w_ok["ok"])
        self.assertTrue(w_ok["results"][0]["ok"])

        w_miss = _req(
            "POST",
            "/act",
            {"actions": [{"op": "wait_for_window", "title": "__SkyEye_NoSuchWindow_XYZ__", "timeout_ms": 80}]},
        )
        self.assertFalse(w_miss["results"][0]["ok"])
        self.assertEqual(w_miss["results"][0]["error"], "wait_timeout")

        ui_json = _req("GET", "/ui?format=json&max=40")
        named = [it for it in ui_json.get("items", []) if it.get("name") and not it.get("password")]
        if named:
            target = named[0]
            wu_ok = _req(
                "POST",
                "/act",
                {
                    "window": ui_json.get("window", ""),
                    "actions": [{
                        "op": "wait_for_ui",
                        "name": target["name"][:20],
                        "control_type": target["type"],
                        "timeout_ms": 1200,
                    }],
                },
            )
            self.assertTrue(wu_ok["ok"])
            self.assertTrue(wu_ok["results"][0]["ok"])
            self.assertEqual(len(wu_ok["results"][0]["rect"]), 4)
        else:
            wu_to = _req(
                "POST",
                "/act",
                {"actions": [{"op": "wait_for_ui", "name": "__SkyEye_Missing_UI__", "timeout_ms": 80}]},
            )
            self.assertEqual(wu_to["results"][0]["error"], "wait_timeout")

        # 3. /macro/list & inline /macro/run
        ml = _req("GET", "/macro/list")
        self.assertTrue(ml["ok"])
        self.assertFalse(ml["recording"])
        self.assertIsInstance(ml["macros"], list)
        mr = _req("POST", "/macro/run", {"steps": [], "speed": 2.0})
        self.assertTrue(mr["ok"])
        self.assertEqual(mr["executed"], 0)

        # Dangerous execution/destructive routes reject even same-origin browser Origin with 403
        tok = _load_token()
        for blocked_path, blocked_body in [
            ("/macro/run", {"steps": []}),
            ("/macro/delete", {"name": "nope"}),
            ("/launch", {"app": "notepad"}),
            ("/stop", {}),
        ]:
            req_blk = urllib.request.Request(
                f"{BASE}{blocked_path}",
                data=json.dumps(blocked_body).encode("utf-8"),
                method="POST",
                headers={
                    "Content-Type": "application/json",
                    "Origin": BASE,
                    "Sec-Fetch-Site": "same-origin",
                    "Authorization": f"Bearer {tok}",
                },
            )
            with self.assertRaises(urllib.error.HTTPError, msg=blocked_path) as ctx_blk:
                urllib.request.urlopen(req_blk, timeout=5)
            try:
                self.assertEqual(ctx_blk.exception.code, 403, blocked_path)
            finally:
                ctx_blk.exception.close()

        # 4. /events SSE auth & Origin guard
        with self.assertRaises(urllib.error.HTTPError) as ctx_unauth:
            urllib.request.urlopen(f"{BASE}/events", timeout=5)
        try:
            self.assertEqual(ctx_unauth.exception.code, 401)
        finally:
            ctx_unauth.exception.close()

        bad_sse = urllib.request.Request(
            f"{BASE}/events",
            headers={"Origin": "https://evil.com", "Authorization": f"Bearer {tok}"},
        )
        with self.assertRaises(urllib.error.HTTPError) as ctx_bad:
            urllib.request.urlopen(bad_sse, timeout=5)
        try:
            self.assertEqual(ctx_bad.exception.code, 403)
        finally:
            ctx_bad.exception.close()

        ok_sse = urllib.request.Request(
            f"{BASE}/events",
            headers={
                "Origin": BASE,
                "Sec-Fetch-Site": "same-origin",
                "Authorization": f"Bearer {tok}",
            },
        )
        with urllib.request.urlopen(ok_sse, timeout=5) as resp:
            self.assertEqual(resp.status, 200)
            self.assertIn("text/event-stream", resp.headers.get("Content-Type", ""))
            chunk = b""
            for _ in range(10):
                line = resp.readline()
                chunk += line
                if b"\"type\":\"hello\"" in chunk or b"\"version\":\"3.0.0\"" in chunk:
                    break
            self.assertIn(b"hello", chunk)

        # 5. doctor --json & update --check
        doc_p = subprocess.run([bin_override, "doctor", "--json"], capture_output=True, text=True, timeout=10, check=False)
        self.assertEqual(doc_p.returncode, 0)
        self.assertEqual(json.loads(doc_p.stdout)["version"], "3.0.0")

        upd_p = subprocess.run([bin_override, "update", "--check"], capture_output=True, text=True, timeout=15, check=False)
        self.assertEqual(upd_p.returncode, 0, f"update --check failed: {upd_p.stderr} {upd_p.stdout}")
        upd_j = json.loads(upd_p.stdout)
        self.assertEqual(upd_j["current"], "3.0.0")
        self.assertIn("update_available", upd_j)


if __name__ == "__main__":
    unittest.main(verbosity=2)
