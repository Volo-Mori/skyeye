"""Verification suite for skyeye-sense MCP server & capture engine."""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path

ONLINE_TESTS = os.environ.get("SKYEYE_ONLINE_TESTS") == "1"
if not ONLINE_TESTS:
    os.environ.setdefault("SKYEYE_DISABLE_WHISPER_WARM", "1")

from PIL import Image

SENSE_DIR = Path(__file__).resolve().parent
ROOT_DIR = SENSE_DIR.parent
if str(SENSE_DIR) not in sys.path:
    sys.path.insert(0, str(SENSE_DIR))

from capture import CLIP_DIR, SenseCapture, delete_clip, prune_clips, wipe_clips  # noqa: E402
from ocr import find_ocr_target, run_ocr  # noqa: E402
from skyeye_bridge import SkyEyeBridge  # noqa: E402


class SkyEyeSenseTests(unittest.TestCase):
    bridge: SkyEyeBridge
    daemon_started_by_test = False

    @classmethod
    def setUpClass(cls) -> None:
        cls.bridge = SkyEyeBridge()
        if not cls.bridge.is_running():
            st = cls.bridge.ensure_daemon(wait_seconds=6.0, overlay=False)
            assert st.get("ok"), f"Failed to start SkyEye v1.0.0 daemon: {st}"
            cls.daemon_started_by_test = True

    @classmethod
    def tearDownClass(cls) -> None:
        if cls.daemon_started_by_test:
            try:
                cls.bridge.stop_daemon()
            except Exception:
                pass
        cls.bridge.close()

    def test_01_skyeye_bridge_auth_and_keepalive(self) -> None:
        wl = self.bridge.windows()
        self.assertTrue(wl.get("ok"))
        self.assertGreater(wl.get("count", 0), 0)
        self.assertIn("elevated", wl["windows"][0])
        st = self.bridge.status()
        self.assertTrue(st.get("ok"))
        self.assertIn(st.get("uia_engine"), ("fastuia-exe-v1.0.0", "rust-uia8-v2", "rust-uia8-v3"))

    def test_02_video_ring_and_contact_sheet(self) -> None:
        cap = SenseCapture(skyeye_bridge=self.bridge)
        try:
            cap.start(fps=30, buffer_seconds=10)
            deadline = time.monotonic() + 6.0
            while time.monotonic() < deadline and cap.status()["ring_gops"] < 2:
                time.sleep(0.1)
            st = cap.status()
            self.assertEqual(st["ring_mode"], "pure_ram")
            self.assertFalse((CLIP_DIR / "ring").exists(), "Disk ring/ folder must NOT exist in pure-RAM mode")
            self.assertGreaterEqual(st["ring_gops"], 2, f"Too few RAM GOPs: {st}")
            frames = cap.get_recent_video(10.0, max_frames=4)
            self.assertGreaterEqual(len(frames), 1, f"Too few extracted frames: {st}")

            sheet_bytes, timeline = cap.build_contact_sheet(frames, target_count=4)
            self.assertGreater(len(sheet_bytes), 2000)
            img = Image.open(io.BytesIO(sheet_bytes))
            self.assertEqual(img.format, "JPEG")
            self.assertLessEqual(img.width, 1536)
            self.assertGreaterEqual(len(timeline), 1)
            self.assertEqual(timeline[-1]["t_offset_s"], 0.0)
        finally:
            cap.stop()
        self.assertFalse(cap.is_running)

    def test_03_wasapi_loopback_silence_and_tone(self) -> None:
        cap = SenseCapture(skyeye_bridge=self.bridge)
        try:
            cap.start(fps=2, buffer_seconds=10)
            # Wait briefly during silence (must NOT hang!)
            t0 = time.monotonic()
            time.sleep(1.2)
            st = cap.status()
            self.assertLess(time.monotonic() - t0, 3.0)
            self.assertIsNone(st.get("audio_error"), f"WASAPI error: {st.get('audio_error')}")
            self.assertTrue(st.get("audio_running"), "WASAPI loopback stream should be active")
            self.assertIsNotNone(st.get("audio_device"))

            # Play a short audible 440Hz sine tone through default WASAPI playback
            def _play_tone() -> None:
                import math
                import numpy as np
                import pyaudiowpatch as pa_mod
                p = pa_mod.PyAudio()
                try:
                    sr = 48000
                    t = np.arange(int(sr * 0.7), dtype=np.float32) / sr
                    wave_data = (np.sin(2.0 * math.pi * 440.0 * t) * 0.25 * 32767.0).astype(np.int16)
                    stereo = np.column_stack([wave_data, wave_data]).reshape(-1)
                    out_s = p.open(format=pa_mod.paInt16, channels=2, rate=sr, output=True)
                    out_s.write(stereo.tobytes())
                    out_s.stop_stream()
                    out_s.close()
                finally:
                    p.terminate()

            bt = threading.Thread(target=_play_tone, daemon=True)
            bt.start()
            bt.join(timeout=3.0)
            time.sleep(0.5)

            pcm, dur = cap.get_recent_audio(5.0)
            self.assertGreaterEqual(dur, 4.5, "Expected timeline-aligned 5s audio slice")
            analysis = cap.analyze_audio(pcm, run_stt=False)
            self.assertGreater(analysis["peak_db"], -45.0, f"Tone not detected immediately in 5s window: {analysis}")
        finally:
            cap.stop()

    @unittest.skipUnless(ONLINE_TESTS, "Set SKYEYE_ONLINE_TESTS=1 to run online Whisper/HuggingFace tests")
    def test_03b_whisper_fallback_zero_stt_error(self) -> None:
        import numpy as np
        cap = SenseCapture(skyeye_bridge=self.bridge)
        try:
            # Generate 1.5s audible tone above silence threshold so Whisper actually runs
            sr = 16000
            t = np.arange(int(sr * 1.5), dtype=np.float32) / sr
            pcm = (np.sin(2.0 * 3.14159 * 440.0 * t) * 0.25 * 32767.0).astype(np.int16)
            analysis = cap.analyze_audio(pcm, run_stt=True)
            self.assertTrue(analysis.get("stt_ran"), f"Whisper did not run: {analysis}")
            self.assertIn(analysis.get("stt_device"), ("cuda", "cpu"))
            for seg in analysis.get("transcript", []):
                self.assertNotIn("stt_error", seg.get("text", ""), f"Whisper error: {seg}")
        finally:
            cap.stop()

    def test_04_mcp_stdio_tools_and_watch_screen(self) -> None:
        proc = subprocess.Popen(
            [sys.executable, str(SENSE_DIR / "mcp_server.py")],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        try:
            def send(obj: dict) -> None:
                assert proc.stdin is not None
                proc.stdin.write(json.dumps(obj) + "\n")
                proc.stdin.flush()

            def recv(expected_id: int, timeout: float = 20.0) -> dict:
                assert proc.stdout is not None
                deadline = time.monotonic() + timeout
                while time.monotonic() < deadline:
                    line = proc.stdout.readline()
                    if not line:
                        err = proc.stderr.read() if proc.stderr else ""
                        raise RuntimeError(f"MCP server exited early. stderr={err}")
                    line = line.strip()
                    if not line:
                        continue
                    msg = json.loads(line)
                    if msg.get("id") == expected_id:
                        return msg
                raise TimeoutError(f"Timed out waiting for MCP id={expected_id}")

            send({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "test_sense", "version": "1.0"},
                },
            })
            init_resp = recv(1)
            self.assertIn("result", init_resp)

            send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

            send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            list_resp = recv(2)
            tool_names = {t["name"] for t in list_resp["result"]["tools"]}
            for expected in (
                "sense_start", "sense_stop", "sense_status",
                "watch_screen", "watch_burst", "act_and_watch", "act_and_replay",
                "grab_video_clip", "delete_clip",
                "sky_ocr", "click_ocr",
                "sky_windows", "sky_ui", "sky_act",
                "sky_launch", "sky_focus", "sky_close", "sky_stop",
            ):
                self.assertIn(expected, tool_names)

            send({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "watch_screen",
                    "arguments": {"seconds": 3, "frames": 4, "include_audio": False},
                },
            })
            watch_resp = recv(3, timeout=25.0)
            content = watch_resp["result"]["content"]
            types = [c.get("type") for c in content]
            self.assertIn("image", types, f"Expected image block in watch_screen, got {types}")
            self.assertIn("text", types, f"Expected text block in watch_screen, got {types}")

            send({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "watch_burst", "arguments": {"seconds": 1.5, "frames": 4}},
            })
            burst_resp = recv(4, timeout=20.0)
            btypes = [c.get("type") for c in burst_resp["result"]["content"]]
            self.assertIn("image", btypes)

            # Verify act_and_watch propagates ok=False when action fails
            send({
                "jsonrpc": "2.0",
                "id": 41,
                "method": "tools/call",
                "params": {
                    "name": "act_and_watch",
                    "arguments": {
                        "steps": [{"op": "focus_window", "window": "__NONEXISTENT_WINDOW_XYZ__"}],
                        "settle_seconds": 0.4,
                        "frames": 2,
                        "include_audio": False,
                    },
                },
            })
            aw_resp = recv(41, timeout=20.0)
            # Note: daemon returns ok:true for handled step failures, so verify propagation against a mocked failure too
            self.assertIn("result", aw_resp)

            send({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "sense_stop", "arguments": {}}})
            stop_resp = recv(5)
            self.assertIn("result", stop_resp)
        finally:
            try:
                proc.terminate()
                proc.wait(timeout=3.0)
            except Exception:
                proc.kill()
                try:
                    proc.wait(timeout=2.0)
                except Exception:
                    pass
            for pipe in (proc.stdin, proc.stdout, proc.stderr):
                if pipe is not None:
                    try:
                        pipe.close()
                    except Exception:
                        pass

    def test_04b_act_and_watch_propagates_action_ok_false(self) -> None:
        import mcp_server
        orig_act = mcp_server.bridge.act
        try:
            mcp_server.bridge.act = lambda *args, **kwargs: {"ok": False, "error": "simulated_failure"}
            res = mcp_server.act_and_watch(
                steps=[{"op": "sleep", "ms": 0}],
                settle_seconds=0.3,
                frames=2,
                include_audio=False,
            )
            text_blocks = [x for x in res if isinstance(x, str)]
            self.assertTrue(text_blocks, "Expected JSON text block")
            data = json.loads(text_blocks[0])
            self.assertFalse(data["ok"], f"Expected top-level ok=False, got: {data}")
            self.assertFalse(data["action"]["ok"])
        finally:
            mcp_server.bridge.act = orig_act
            mcp_server.capture.stop()

    def test_05_grab_video_clip_and_auto_cleanup(self) -> None:
        cap = SenseCapture(skyeye_bridge=self.bridge)
        try:
            cap.start(fps=30, buffer_seconds=15)
            self.assertFalse((CLIP_DIR / "ring").exists(), "Disk ring/ folder must NOT exist in pure-RAM mode")
            # Speak a short phrase via SAPI while pure-RAM ring is filling
            def _speak() -> None:
                subprocess.run(
                    [
                        "powershell", "-NoProfile", "-Command",
                        'Add-Type -AssemblyName System.Speech; $s=New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.Speak("Pure RAM ShadowPlay replay test");',
                    ],
                    capture_output=True, timeout=10,
                )
            st_t = threading.Thread(target=_speak, daemon=True)
            st_t.start()
            st_t.join(timeout=8.0)
            time.sleep(0.4)

            res = cap.grab_video_clip(seconds=4.0, fps=30, max_width=960, include_audio=True, mode="replay")
            print(f"\n[PURE_RAM_REPLAY_BENCH] {json.dumps(res)}")
            self.assertTrue(res.get("ok"), f"grab_video_clip replay failed: {res}")
            self.assertEqual(res.get("mode"), "replay")
            self.assertEqual(res.get("ring_mode"), "pure_ram")
            self.assertEqual(res.get("fps"), 30)
            self.assertFalse((CLIP_DIR / "ring").exists(), "Disk ring/ folder must NOT exist")
            self.assertLess(res.get("encode_ms", 99999), 1000.0, f"Replay too slow: {res}")
            clip_path = Path(res["path"])
            self.assertTrue(clip_path.exists())
            self.assertGreater(clip_path.stat().st_size, 5000)
            self.assertTrue(res.get("has_audio"), f"Expected has_audio=True: {res}")
            self.assertGreater(res.get("audio_peak_db", -96.0), -45.0, f"Expected non-silent replay audio: {res}")
            self.assertIsInstance(res.get("window_timeline"), list)

            # Verify ffprobe sees BOTH h264 (yuv420p) video and aac audio streams
            probe = subprocess.run(
                [
                    "ffprobe", "-v", "error",
                    "-show_entries", "stream=codec_type,codec_name,pix_fmt,r_frame_rate",
                    "-of", "json", str(clip_path),
                ],
                capture_output=True, text=True, timeout=10, check=True,
            )
            streams = json.loads(probe.stdout).get("streams", [])
            v_streams = [s for s in streams if s.get("codec_type") == "video"]
            a_streams = [s for s in streams if s.get("codec_type") == "audio"]
            self.assertGreaterEqual(len(v_streams), 1, f"Missing video stream: {streams}")
            self.assertEqual(v_streams[0].get("codec_name"), "h264")
            self.assertEqual(v_streams[0].get("pix_fmt"), "yuv420p")
            self.assertGreaterEqual(len(a_streams), 1, f"Missing audio stream: {streams}")
            self.assertEqual(a_streams[0].get("codec_name"), "aac")

            # Reject path traversal outside CLIP_DIR
            bad = delete_clip(str(ROOT_DIR / "README.md"))
            self.assertFalse(bad.get("ok"))

            # Delete valid clip
            ok = delete_clip(str(clip_path))
            self.assertTrue(ok.get("ok"))
            self.assertTrue(ok.get("deleted"))
            self.assertFalse(clip_path.exists())

            # Test auto-pruning (keep max 2)
            CLIP_DIR.mkdir(parents=True, exist_ok=True)
            for i in range(4):
                p = CLIP_DIR / f"dummy_{i}.mp4"
                p.write_bytes(b"0" * 16)
                time.sleep(0.02)
            removed = prune_clips(max_age_s=600.0, max_count=2)
            self.assertGreaterEqual(removed, 2)
            remaining = [p for p in CLIP_DIR.iterdir() if p.is_file()]
            self.assertLessEqual(len(remaining), 2)
        finally:
            cap.stop()

        self.assertFalse((CLIP_DIR / "ring").exists())
        clip_left = [p for p in CLIP_DIR.iterdir() if p.is_file()] if CLIP_DIR.exists() else []
        self.assertEqual(len(clip_left), 0, f"Clip files leaked: {clip_left}")

    def test_06_act_and_replay_single_trip(self) -> None:
        import mcp_server
        try:
            res = mcp_server.act_and_replay(
                steps=[{"op": "wait_settle", "timeout_ms": 300, "quiet_ms": 50}],
                settle_seconds=0.5,
                return_mp4=True,
                include_ui=True,
                include_audio=ONLINE_TESTS,
            )
            data = json.loads(res[0])
            self.assertTrue(data.get("ok"), f"act_and_replay failed: {data}")
            self.assertIn("action", data)
            self.assertIn("ui_tree", data)
            self.assertIn("replay", data)
            self.assertTrue(data["replay"].get("ok"), f"replay failed: {data['replay']}")
            self.assertEqual(data["replay"].get("mode"), "replay")
            if data["replay"].get("path"):
                delete_clip(data["replay"]["path"])
        finally:
            mcp_server.capture.stop()


    def test_07_winrt_ocr_and_click_target(self) -> None:
        # Cold call + warm call (cached OcrEngine singleton)
        _ = run_ocr(window="")
        res = run_ocr(window="")
        print(f"\n[OCR_BENCH] count={res.get('count')} ocr_ms={res.get('ocr_ms')}")
        self.assertTrue(res.get("ok"), f"WinRT OCR failed: {res}")
        self.assertGreater(res.get("count", 0), 0, f"Expected visible text on screen: {res}")
        first_line = res["lines"][0]
        for key in ("text", "x", "y", "w", "h", "cx", "cy"):
            self.assertIn(key, first_line)
        sample_word = first_line["text"].split()[0]
        tgt = find_ocr_target(sample_word, window="")
        self.assertIsNotNone(tgt, f"find_ocr_target failed for {sample_word!r}")
        assert tgt is not None
        self.assertGreaterEqual(tgt["cx"], 0)
        self.assertGreaterEqual(tgt["cy"], 0)

    def test_08_ui_diff_reduces_tokens(self) -> None:
        full = self.bridge.ui(max_nodes=40, diff_only=False)
        self.assertTrue(full.get("ok"), f"Full UI failed: {full}")
        delta = self.bridge.ui(max_nodes=40, diff_only=True)
        self.assertTrue(delta.get("ok"), f"Diff UI failed: {delta}")
        self.assertTrue(delta.get("diff"), f"Expected diff=True on second call: {delta}")
        self.assertIn("unchanged_count", delta)
        print(f"\n[UI_DIFF_BENCH] full_chars={len(full['text'])} delta_chars={len(delta['text'])} unchanged={delta['unchanged_count']}")
        if full.get("count", 0) >= 3:
            self.assertLess(len(delta["text"]), len(full["text"]))


if __name__ == "__main__":
    unittest.main(verbosity=2)
