"""Rolling screen + WASAPI loopback system-audio ring buffer for skyeye-sense.

Key design choices:
- Zero mic / no voice mode: captures Windows playback loopback ONLY via PyAudioWPatch.
- Non-blocking callback mode for audio so silent speakers NEVER block/hang.
- Auto-recovers if default playback device switches (e.g. speakers <-> headphones).
- Zero idle waste: opt-in capture with 5-minute auto-idle-stop watchdog.
- Primary video capture: ffmpeg ddagrab -> scale 1280w -> MJPEG pipe.
  Automatic fallbacks: ffmpeg gdigrab -> SkyEye v1.0.0 /frame.
- Lazy faster-whisper STT loaded ONLY when audio exceeds -45 dBFS.
"""

from __future__ import annotations

import atexit
import collections
import ctypes
import io
import math
import os
import shutil
import subprocess
import tempfile
import threading
import time
import wave
from pathlib import Path
from typing import Any, Deque, Dict, List, Optional, Tuple

import numpy as np
from PIL import Image, ImageDraw, ImageFont

try:
    import pyaudiowpatch as pyaudio
except ImportError:
    pyaudio = None  # type: ignore

TARGET_SR = 16000
CHUNK_SECONDS = 0.5
CHUNK_SAMPLES = int(TARGET_SR * CHUNK_SECONDS)
SILENCE_THRESHOLD_DBFS = -45.0
LOUD_EVENT_DBFS = -28.0
DEFAULT_IDLE_TIMEOUT_S = 300.0  # 5 minutes
CLIP_DIR = Path(tempfile.gettempdir()) / "skyeye_sense"
MAX_CLIP_AGE_S = 600.0  # 10 minutes
MAX_CLIPS = 2

user32 = ctypes.windll.user32


def prune_clips(max_age_s: float = MAX_CLIP_AGE_S, max_count: int = MAX_CLIPS) -> int:
    """Delete clips older than max_age_s and keep at most max_count newest clips."""
    if not CLIP_DIR.exists():
        return 0
    removed = 0
    now = time.time()
    files: List[Tuple[float, Path]] = []
    for p in CLIP_DIR.iterdir():
        if not p.is_file():
            continue
        try:
            st = p.stat()
            if (now - st.st_mtime) > max_age_s:
                p.unlink(missing_ok=True)
                removed += 1
            else:
                files.append((st.st_mtime, p))
        except Exception:
            pass
    files.sort(key=lambda item: item[0], reverse=True)
    for _, old_p in files[max(0, max_count):]:
        try:
            old_p.unlink(missing_ok=True)
            removed += 1
        except Exception:
            pass
    return removed


def wipe_clips() -> int:
    """Remove all exported clips AND ring/ segments inside %TEMP%\\skyeye_sense\\ cleanly."""
    if not CLIP_DIR.exists():
        return 0
    removed = 0
    for p in list(CLIP_DIR.iterdir()):
        try:
            if p.is_file():
                p.unlink(missing_ok=True)
                removed += 1
            elif p.is_dir():
                for child in list(p.rglob("*")):
                    if child.is_file():
                        child.unlink(missing_ok=True)
                        removed += 1
                shutil.rmtree(p, ignore_errors=True)
        except Exception:
            pass
    return removed


def delete_clip(path: str) -> Dict[str, Any]:
    """Safely delete a clip strictly inside %TEMP%\\skyeye_sense\\."""
    if not path:
        return {"ok": False, "error": "empty path"}
    try:
        base = CLIP_DIR.resolve()
        target = Path(path).resolve()
        if target.parent != base and base not in target.parents:
            return {"ok": False, "error": "path outside skyeye_sense clip directory"}
        if not target.exists():
            return {"ok": True, "deleted": False, "path": str(target)}
        target.unlink()
        return {"ok": True, "deleted": True, "path": str(target)}
    except Exception as e:
        return {"ok": False, "error": str(e)}


atexit.register(wipe_clips)


def _foreground_title() -> str:
    try:
        hwnd = user32.GetForegroundWindow()
        if not hwnd:
            return ""
        length = user32.GetWindowTextLengthW(hwnd)
        if length <= 0:
            return ""
        buf = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, buf, length + 1)
        return buf.value
    except Exception:
        return ""


def _ffmpeg_has_filter(name: str) -> bool:
    if not shutil.which("ffmpeg"):
        return False
    try:
        res = subprocess.run(
            ["ffmpeg", "-hide_banner", "-filters"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        return f" {name} " in res.stdout
    except Exception:
        return False


def _ffmpeg_has_encoder(name: str) -> bool:
    if not shutil.which("ffmpeg"):
        return False
    try:
        res = subprocess.run(
            ["ffmpeg", "-hide_banner", "-encoders"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        return f" {name} " in res.stdout
    except Exception:
        return False


def _load_badge_font(size: int = 16) -> ImageFont.ImageFont:
    for candidate in (
        r"C:\Windows\Fonts\consolab.ttf",
        r"C:\Windows\Fonts\seguisb.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
    ):
        if os.path.exists(candidate):
            try:
                return ImageFont.truetype(candidate, size=size)
            except Exception:
                pass
    return ImageFont.load_default()


def _pcm_to_wav_bytes(pcm: np.ndarray, sample_rate: int = TARGET_SR) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(pcm.astype(np.int16, copy=False).tobytes())
    return buf.getvalue()


def _dbfs(val_norm: float) -> float:
    if val_norm <= 1e-9:
        return -96.0
    return round(20.0 * math.log10(val_norm), 1)


def _resample_to_16k_mono(raw_bytes: bytes, channels: int, src_rate: int) -> np.ndarray:
    if not raw_bytes or channels <= 0 or src_rate <= 0:
        return np.zeros(0, dtype=np.int16)
    samples = np.frombuffer(raw_bytes, dtype=np.int16)
    if channels > 1:
        usable = (samples.size // channels) * channels
        if usable == 0:
            return np.zeros(0, dtype=np.int16)
        mono = samples[:usable].reshape(-1, channels).astype(np.float32).mean(axis=1)
    else:
        mono = samples.astype(np.float32)

    if src_rate == TARGET_SR or mono.size == 0:
        return np.clip(mono, -32768, 32767).astype(np.int16)

    out_len = max(1, int(round(mono.size * (TARGET_SR / float(src_rate)))))
    x_old = np.linspace(0.0, 1.0, num=mono.size, endpoint=False)
    x_new = np.linspace(0.0, 1.0, num=out_len, endpoint=False)
    resamp = np.interp(x_new, x_old, mono)
    return np.clip(resamp, -32768, 32767).astype(np.int16)


class SenseCapture:
    """Thread-safe rolling screen + WASAPI loopback ring buffer with lazy STT."""

    def __init__(
        self,
        skyeye_bridge: Any = None,
        idle_timeout_s: float = DEFAULT_IDLE_TIMEOUT_S,
        whisper_model_name: str = "tiny.en",
    ) -> None:
        self._bridge = skyeye_bridge
        self._idle_timeout_s = idle_timeout_s
        self._whisper_model_name = whisper_model_name

        self._lock = threading.Lock()
        self._running = False
        self._fps = 30
        self._buffer_seconds = 30
        self._video_backend = "stopped"
        self._ring_codec = "none"
        self._last_access_ts = 0.0

        # 100% pure-RAM ShadowPlay GOP ring: tuples of (start_mono, end_mono, gop_bytes)
        # Zero disk writes during recording/idle.
        self._gop_buf: Deque[Tuple[float, float, bytes]] = collections.deque()
        self._gop_bytes_total = 0
        self._gop_lock = threading.Lock()
        # Foreground window timeline: tuples of (mono_ts, wall_ts, fg_title)
        self._fg_timeline: Deque[Tuple[float, float, str]] = collections.deque(maxlen=400)
        self._video_buf: Deque[Tuple[float, float, bytes, str]] = collections.deque(maxlen=90)
        self._video_thread: Optional[threading.Thread] = None
        self._fg_thread: Optional[threading.Thread] = None
        self._ffmpeg_proc: Optional[subprocess.Popen[bytes]] = None

        # Audio buffer: tuples of (end_mono_ts, end_wall_ts, pcm_int16_array)
        self._audio_buf: Deque[Tuple[float, float, np.ndarray]] = collections.deque(maxlen=1500)
        self._audio_pending = np.zeros(0, dtype=np.int16)
        self._audio_lock = threading.Lock()
        self._audio_thread: Optional[threading.Thread] = None
        self._audio_device_name = ""
        self._audio_last_rms_db = -96.0
        self._audio_error = ""
        self._audio_running = False
        self._video_ready = threading.Event()
        self._audio_ready = threading.Event()

        # Idle watchdog
        self._watchdog_thread: Optional[threading.Thread] = None

        # Lazy faster-whisper model
        self._whisper = None
        self._whisper_device: Optional[str] = None
        self._whisper_lock = threading.Lock()

        self._has_ddagrab = _ffmpeg_has_filter("ddagrab")
        self._has_gdigrab = _ffmpeg_has_filter("gdigrab")
        self._has_nvenc = _ffmpeg_has_encoder("h264_nvenc")

    def touch(self) -> None:
        self._last_access_ts = time.monotonic()

    @property
    def is_running(self) -> bool:
        return self._running

    def start(self, fps: int = 30, buffer_seconds: int = 30) -> Dict[str, Any]:
        fps = max(1, min(30, int(fps)))
        buffer_seconds = max(5, min(60, int(buffer_seconds)))

        with self._lock:
            if self._running and fps == self._fps and buffer_seconds == self._buffer_seconds:
                self.touch()
                return self.status()

        # Restart cleanly if params changed
        if self._running:
            self.stop()

        with self._gop_lock:
            self._gop_buf.clear()
            self._gop_bytes_total = 0

        with self._lock:
            self._fps = fps
            self._buffer_seconds = buffer_seconds
            self._fg_timeline.clear()
            self._video_buf = collections.deque(maxlen=max(10, 3 * buffer_seconds))
            self._audio_buf = collections.deque(maxlen=max(200, buffer_seconds * 40))
            self._audio_pending = np.zeros(0, dtype=np.int16)
            self._audio_error = ""
            self._ring_codec = "none"
            self._running = True
            self._last_access_ts = time.monotonic()
            self._video_ready.clear()
            self._audio_ready.clear()

        self._video_thread = threading.Thread(target=self._video_loop, daemon=True, name="sense-video-ring")
        self._audio_thread = threading.Thread(target=self._audio_loop, daemon=True, name="sense-audio")
        self._fg_thread = threading.Thread(target=self._fg_loop, daemon=True, name="sense-fg")
        self._watchdog_thread = threading.Thread(target=self._idle_watchdog, daemon=True, name="sense-watchdog")

        self._video_thread.start()
        self._audio_thread.start()
        self._fg_thread.start()
        self._watchdog_thread.start()
        # Pre-warm CPU int8 Whisper in background (0 VRAM, ~0ms first-transcribe load lag)
        if os.environ.get("SKYEYE_DISABLE_WHISPER_WARM") != "1":
            threading.Thread(target=self._warm_whisper_bg, daemon=True, name="sense-whisper-warm").start()

        # Wait briefly for first .ts ring segment & WASAPI stream readiness (up to 3.0s total)
        deadline = time.monotonic() + 3.0
        if not self._video_ready.is_set():
            self._video_ready.wait(timeout=max(0.05, deadline - time.monotonic()))
        if not self._audio_ready.is_set() and time.monotonic() < deadline:
            self._audio_ready.wait(timeout=max(0.05, deadline - time.monotonic()))
        return self.status()

    def _warm_whisper_bg(self) -> None:
        try:
            self._ensure_whisper(force_cpu=True)
        except Exception:
            pass

    def _fg_loop(self) -> None:
        last_fg = None
        while self._running:
            fg = _foreground_title()
            if fg != last_fg:
                now_m = time.monotonic()
                now_w = time.time()
                with self._lock:
                    self._fg_timeline.append((now_m, now_w, fg))
                last_fg = fg
            time.sleep(0.25)

    def stop(self) -> Dict[str, Any]:
        with self._lock:
            self._running = False
            self._audio_running = False
            proc = self._ffmpeg_proc
            self._ffmpeg_proc = None
            self._video_backend = "stopped"

        if proc is not None:
            try:
                proc.terminate()
                proc.wait(timeout=1.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

        for t in (self._video_thread, self._audio_thread, self._fg_thread):
            if t is not None and t.is_alive() and t is not threading.current_thread():
                t.join(timeout=1.5)

        wipe_clips()
        return self.status()

    def _idle_watchdog(self) -> None:
        while self._running:
            time.sleep(5.0)
            if not self._running:
                break
            if time.monotonic() - self._last_access_ts >= self._idle_timeout_s:
                self.stop()
                break

    # ------------------------------------------------------------------
    # 100% pure-RAM ShadowPlay GOP ring (0 bytes/sec written to disk):
    # ddagrab (direct d3d11 -> h264_nvenc) -> mpegts pipe:1 -> PAT GOP deque
    # ------------------------------------------------------------------
    def _build_ring_cmd(self, backend: str, vcodec: str, zero_copy: bool = True) -> List[str]:
        fps = self._fps
        if backend == "ddagrab":
            cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error",
                "-f", "lavfi",
                "-i", f"ddagrab=framerate={fps}:draw_mouse=1",
            ]
            if not zero_copy:
                cmd += ["-vf", "hwdownload,format=bgra,scale=960:-2,format=yuv420p"]
        else:
            cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error",
                "-f", "gdigrab",
                "-framerate", str(fps),
                "-draw_mouse", "1",
                "-i", "desktop",
                "-vf", "scale=960:-2,format=yuv420p",
            ]

        if vcodec == "h264_nvenc":
            cmd += [
                "-c:v", "h264_nvenc",
                "-preset", "p1", "-tune", "ull", "-zerolatency", "1",
                "-delay", "0", "-g", str(fps), "-forced-idr", "1",
                "-rc", "vbr", "-cq", "30", "-maxrate", "2500k", "-bufsize", "5000k",
            ]
        else:
            cmd += [
                "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                "-g", str(fps), "-keyint_min", str(fps), "-sc_threshold", "0",
                "-crf", "28", "-maxrate", "2500k", "-bufsize", "5000k",
            ]
        cmd += [
            "-f", "mpegts",
            "-mpegts_flags", "+resend_headers",
            "pipe:1",
        ]
        return cmd

    def _push_gop(self, start_m: float, end_m: float, data: bytes) -> None:
        if not data:
            return
        cutoff = end_m - float(self._buffer_seconds + 2)
        with self._gop_lock:
            self._gop_buf.append((start_m, end_m, data))
            self._gop_bytes_total += len(data)
            while self._gop_buf and self._gop_buf[0][1] < cutoff:
                _, _, old = self._gop_buf.popleft()
                self._gop_bytes_total -= len(old)

    def _fg_at(self, wall_ts: float) -> str:
        with self._lock:
            snap = list(self._fg_timeline)
        best = ""
        for _m, w, title in snap:
            if w <= wall_ts:
                best = title
            else:
                break
        if not best and snap:
            best = snap[-1][2]
        return best or _foreground_title()

    def _window_timeline_between(self, wall_start: float, wall_end: float) -> List[Dict[str, Any]]:
        with self._lock:
            snap = list(self._fg_timeline)
        out: List[Dict[str, Any]] = []
        prev_before = None
        for _m, w, title in snap:
            if w <= wall_start:
                prev_before = title
            elif w <= wall_end:
                out.append({"t_s": round(max(0.0, w - wall_start), 2), "window": title})
        if prev_before is not None:
            out.insert(0, {"t_s": 0.0, "window": prev_before})
        elif not out:
            out.append({"t_s": 0.0, "window": _foreground_title()})
        return out

    def _run_ring_encoder(self, backend: str, vcodec: str, zero_copy: bool) -> bool:
        cmd = self._build_ring_cmd(backend, vcodec, zero_copy=zero_copy)
        try:
            proc = subprocess.Popen(
                cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                bufsize=0,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
        except Exception:
            return False

        label = f"{backend}_zerocopy_ram" if (backend == "ddagrab" and zero_copy and vcodec == "h264_nvenc") else f"{backend}_ram"
        with self._lock:
            self._ffmpeg_proc = proc
            self._video_backend = label
            self._ring_codec = vcodec

        got_gop = False
        raw = bytearray()
        cur_gop = bytearray()
        cur_start = time.monotonic()
        assert proc.stdout is not None
        try:
            while self._running:
                chunk = proc.stdout.read(65536)
                if not chunk:
                    break
                raw.extend(chunk)
                pos = 0
                raw_len = len(raw)
                while pos + 188 <= raw_len:
                    if raw[pos] != 0x47:
                        nxt = raw.find(b"\x47", pos + 1)
                        if nxt == -1:
                            pos = raw_len
                            break
                        pos = nxt
                        continue
                    pkt = raw[pos : pos + 188]
                    pusi = (pkt[1] & 0x40) != 0
                    pid = ((pkt[1] & 0x1F) << 8) | pkt[2]
                    if pid == 0x0000 and pusi and cur_gop:
                        now_m = time.monotonic()
                        self._push_gop(cur_start, now_m, bytes(cur_gop))
                        cur_gop.clear()
                        cur_start = now_m
                        if not got_gop:
                            got_gop = True
                            self._video_ready.set()
                    cur_gop.extend(pkt)
                    pos += 188
                if pos > 0:
                    del raw[:pos]
                # Guard against runaway buffer if sync byte lost
                if len(cur_gop) > 12 * 1024 * 1024:
                    now_m = time.monotonic()
                    self._push_gop(cur_start, now_m, bytes(cur_gop))
                    cur_gop.clear()
                    cur_start = now_m
        finally:
            try:
                if proc.stdout is not None:
                    proc.stdout.close()
            except Exception:
                pass
            try:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=1.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
            with self._lock:
                if self._ffmpeg_proc is proc:
                    self._ffmpeg_proc = None
        return got_gop

    def _extract_jpeg_from_ts_bytes(self, ts_bytes: bytes, max_width: int = 960) -> Optional[bytes]:
        if not ts_bytes:
            return None
        try:
            res = subprocess.run(
                [
                    "ffmpeg", "-hide_banner", "-loglevel", "error",
                    "-f", "mpegts", "-i", "pipe:0",
                    "-frames:v", "1",
                    "-vf", f"scale='min({max_width},iw)':-2",
                    "-c:v", "mjpeg", "-q:v", "6",
                    "-f", "image2pipe", "pipe:1",
                ],
                input=ts_bytes,
                capture_output=True,
                timeout=3.0,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            if res.returncode == 0 and res.stdout and res.stdout.startswith(b"\xff\xd8"):
                return res.stdout
        except Exception:
            pass
        return None

    def _video_loop(self) -> None:
        attempts: List[Tuple[str, str, bool]] = []
        if self._has_ddagrab:
            if self._has_nvenc:
                attempts.append(("ddagrab", "h264_nvenc", True))   # zero-copy d3d11 -> NVENC
                attempts.append(("ddagrab", "h264_nvenc", False))  # fallback hwdownload -> NVENC
            attempts.append(("ddagrab", "libx264", False))
        if self._has_gdigrab:
            if self._has_nvenc:
                attempts.append(("gdigrab", "h264_nvenc", False))
            attempts.append(("gdigrab", "libx264", False))

        for backend, vcodec, zero_copy in attempts:
            if not self._running:
                break
            ok = self._run_ring_encoder(backend, vcodec, zero_copy)
            if ok or not self._running:
                return
        if self._running:
            self._run_skyeye_frame_fallback()

    def _extract_jpeg_from_ts(self, ts_path: Path, max_width: int = 960) -> Optional[bytes]:
        try:
            res = subprocess.run(
                [
                    "ffmpeg", "-hide_banner", "-loglevel", "error",
                    "-i", str(ts_path),
                    "-frames:v", "1",
                    "-vf", f"scale='min({max_width},iw)':-2",
                    "-c:v", "mjpeg", "-q:v", "6",
                    "-f", "image2pipe", "pipe:1",
                ],
                capture_output=True,
                timeout=3.0,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            if res.returncode == 0 and res.stdout and res.stdout.startswith(b"\xff\xd8"):
                return res.stdout
        except Exception:
            pass
        return None

    def _run_skyeye_frame_fallback(self) -> None:
        with self._lock:
            self._video_backend = "skyeye_frame"
        self._video_ready.set()
        interval = 1.0 / max(1, self._fps)
        while self._running:
            t0 = time.monotonic()
            try:
                if self._bridge is not None:
                    res = self._bridge.frame(maxw=1280, quality=75)
                    p = res.get("path")
                    if res.get("ok") and p and os.path.exists(p):
                        jpeg = Path(p).read_bytes()
                        now_m = time.monotonic()
                        now_w = time.time()
                        fg = _foreground_title()
                        with self._lock:
                            self._video_buf.append((now_m, now_w, jpeg, fg))
            except Exception:
                pass
            rem = interval - (time.monotonic() - t0)
            if rem > 0:
                time.sleep(rem)

    def _unused_legacy_video_loop(self) -> None:
        while self._running:
            if self._has_ddagrab:
                ok = False
                if ok and not self._running:
                    break
                if not ok and self._running:
                    self._has_ddagrab = False
                    continue
            if self._has_gdigrab and self._running:
                ok = False
                if ok and not self._running:
                    break
                if not ok and self._running:
                    self._has_gdigrab = False
                    continue
            if self._running:
                self._run_skyeye_frame_fallback()
                break

    # ------------------------------------------------------------------
    # WASAPI loopback audio loop (non-blocking callback + device recovery)
    # ------------------------------------------------------------------
    def _push_pcm(self, pcm_16k: np.ndarray, end_m: Optional[float] = None, end_w: Optional[float] = None) -> None:
        if pcm_16k.size == 0:
            return
        now_m = time.monotonic() if end_m is None else end_m
        now_w = time.time() if end_w is None else end_w
        rms = float(np.sqrt(np.mean(pcm_16k.astype(np.float32) ** 2))) / 32768.0
        rms_db = _dbfs(rms)
        cutoff = now_m - float(self._buffer_seconds) - 1.0
        with self._audio_lock:
            self._audio_last_rms_db = rms_db
            self._audio_buf.append((now_m, now_w, pcm_16k.copy()))
            while self._audio_buf and self._audio_buf[0][0] < cutoff:
                self._audio_buf.popleft()

    def _audio_loop(self) -> None:
        if pyaudio is None:
            self._audio_error = "PyAudioWPatch not installed"
            return

        while self._running:
            pa = None
            stream = None
            try:
                pa = pyaudio.PyAudio()
                loopback = pa.get_default_wasapi_loopback()
                dev_idx = int(loopback["index"])
                dev_name = str(loopback.get("name", "WASAPI Loopback"))
                channels = int(loopback["maxInputChannels"])
                src_rate = int(loopback["defaultSampleRate"])
                self._audio_device_name = dev_name
                self._audio_error = ""
                self._audio_running = True

                def _cb(in_data, _frame_count, _time_info, _status):
                    if in_data:
                        # Stamp at arrival time so silent gaps never shift timestamps
                        arr_m = time.monotonic()
                        arr_w = time.time()
                        pcm = _resample_to_16k_mono(in_data, channels, src_rate)
                        self._push_pcm(pcm, end_m=arr_m, end_w=arr_w)
                    return (None, pyaudio.paContinue if self._running else pyaudio.paComplete)

                stream = pa.open(
                    format=pyaudio.paInt16,
                    channels=channels,
                    rate=src_rate,
                    frames_per_buffer=max(512, int(src_rate * 0.05)),
                    input=True,
                    input_device_index=dev_idx,
                    stream_callback=_cb,
                )
                stream.start_stream()
                self._audio_ready.set()

                # Monitor loop: detect stop or default playback device switch
                check_tick = 0
                while self._running and stream.is_active():
                    time.sleep(0.25)
                    check_tick += 1
                    if check_tick >= 12:  # every ~3s check if default device changed
                        check_tick = 0
                        try:
                            cur = pa.get_default_wasapi_loopback()
                            if cur.get("name") != dev_name:
                                break  # device switched -> reopen cleanly
                        except Exception:
                            break
            except Exception as e:
                self._audio_error = str(e)
                self._audio_running = False
                if self._running:
                    time.sleep(1.5)
            finally:
                self._audio_running = False
                if stream is not None:
                    try:
                        stream.stop_stream()
                    except Exception:
                        pass
                    try:
                        stream.close()
                    except Exception:
                        pass
                if pa is not None:
                    try:
                        pa.terminate()
                    except Exception:
                        pass

    # ------------------------------------------------------------------
    # Public status & slicing helpers
    # ------------------------------------------------------------------
    def status(self) -> Dict[str, Any]:
        with self._gop_lock:
            n_gops = len(self._gop_buf)
            gop_bytes = self._gop_bytes_total
            gop_dur = round(max(0.0, self._gop_buf[-1][1] - self._gop_buf[0][0]), 2) if n_gops else 0.0
        with self._lock:
            if n_gops:
                n_frames = n_gops
                buffered_video_s = min(float(self._buffer_seconds), gop_dur)
            else:
                n_frames = len(self._video_buf)
                buffered_video_s = 0.0
                if n_frames >= 2:
                    buffered_video_s = round(self._video_buf[-1][0] - self._video_buf[0][0], 2)
            backend = self._video_backend
            ring_codec = self._ring_codec
            running = self._running
            fps = self._fps
            buf_s = self._buffer_seconds

        with self._audio_lock:
            n_chunks = len(self._audio_buf)
            total_samples = sum(c[2].size for c in self._audio_buf)
            buffered_audio_s = round(total_samples / float(TARGET_SR), 2)
            last_rms = self._audio_last_rms_db

        return {
            "ok": True,
            "running": running,
            "fps": fps,
            "buffer_seconds": buf_s,
            "video_backend": backend,
            "ring_codec": ring_codec,
            "ring_mode": "pure_ram",
            "ring_gops": n_gops,
            "ring_ram_mb": round(gop_bytes / (1024.0 * 1024.0), 2),
            "video_frames": n_frames,
            "buffered_video_s": buffered_video_s,
            "audio_running": self._audio_running,
            "audio_device": self._audio_device_name or None,
            "audio_chunks": n_chunks,
            "buffered_audio_s": buffered_audio_s,
            "audio_last_rms_db": last_rms,
            "audio_error": self._audio_error or None,
            "whisper_device": self._whisper_device,
            "has_ddagrab": self._has_ddagrab,
            "has_nvenc": self._has_nvenc,
            "idle_timeout_s": self._idle_timeout_s,
        }

    def get_recent_video(self, seconds: float, max_frames: int = 6) -> List[Tuple[float, float, bytes, str]]:
        seconds = max(0.5, min(float(self._buffer_seconds), float(seconds)))
        now_m = time.monotonic()
        now_w = time.time()
        cutoff_m = now_m - seconds
        with self._gop_lock:
            snap = list(self._gop_buf)
        if snap:
            chosen = [g for g in snap if g[1] >= cutoff_m]
            if not chosen:
                chosen = snap[-max(1, min(len(snap), 4)):]
            cap = max(1, min(9, int(max_frames)))
            # Build small self-contained slices starting at evenly spaced indices (with ~0.5s lead-in for IDR)
            idxs = [0] if len(chosen) <= 1 else [int(round(i * (len(chosen) - 1) / float(min(cap, len(chosen)) - 1))) for i in range(min(cap, len(chosen)))]
            idxs = list(dict.fromkeys(idxs))
            from concurrent.futures import ThreadPoolExecutor

            def _grab_idx(idx: int) -> Optional[Tuple[float, float, bytes, str]]:
                lead_start = max(0, idx - 3)
                ts_bytes = b"".join(g[2] for g in chosen[lead_start : idx + 1])
                jpg = self._extract_jpeg_from_ts_bytes(ts_bytes, max_width=960)
                if not jpg:
                    return None
                m_ts = chosen[idx][1]
                w_ts = now_w - (now_m - m_ts)
                return (m_ts, w_ts, jpg, self._fg_at(w_ts))

            with ThreadPoolExecutor(max_workers=min(4, max(1, len(idxs)))) as ex:
                out = [r for r in ex.map(_grab_idx, idxs) if r is not None]
            if out:
                return out
        cutoff = now_m - seconds
        with self._lock:
            return [f for f in self._video_buf if f[0] >= cutoff]

    def _slice_audio_timeline(self, t_start: float, t_end: float) -> np.ndarray:
        """Build a zero-filled 16 kHz mono PCM array for [t_start, t_end] placing chunks at exact offsets."""
        total_samples = max(0, int(round((t_end - t_start) * TARGET_SR)))
        if total_samples == 0:
            return np.zeros(0, dtype=np.int16)
        out = np.zeros(total_samples, dtype=np.int16)
        with self._audio_lock:
            snapshot = list(self._audio_buf)
        for end_ts, _wall_ts, chunk in snapshot:
            if chunk.size == 0:
                continue
            chunk_dur = chunk.size / float(TARGET_SR)
            chunk_start = end_ts - chunk_dur
            if end_ts <= t_start or chunk_start >= t_end:
                continue
            ov_start = max(chunk_start, t_start)
            ov_end = min(end_ts, t_end)
            src_i = max(0, int(round((ov_start - chunk_start) * TARGET_SR)))
            dst_i = max(0, int(round((ov_start - t_start) * TARGET_SR)))
            n = min(int(round((ov_end - ov_start) * TARGET_SR)), chunk.size - src_i, total_samples - dst_i)
            if n > 0:
                out[dst_i : dst_i + n] = chunk[src_i : src_i + n]
        return out

    def get_recent_audio(self, seconds: float) -> Tuple[np.ndarray, float]:
        seconds = max(0.5, min(float(self._buffer_seconds), float(seconds)))
        t_end = time.monotonic()
        t_start = t_end - seconds
        pcm = self._slice_audio_timeline(t_start, t_end)
        dur_s = round(pcm.size / float(TARGET_SR), 2)
        return pcm, dur_s

    # ------------------------------------------------------------------
    # Audio analysis + lazy faster-whisper STT
    # ------------------------------------------------------------------
    def _load_whisper(self, device: str, compute_type: str = "int8"):
        from faster_whisper import WhisperModel
        return WhisperModel(
            self._whisper_model_name,
            device=device,
            compute_type=compute_type,
        )

    def _ensure_whisper(self, force_cpu: bool = False):
        with self._whisper_lock:
            if not force_cpu and self._whisper is not None:
                return self._whisper
            if force_cpu or self._whisper_device == "cpu":
                self._whisper = self._load_whisper("cpu", "int8")
                self._whisper_device = "cpu"
                return self._whisper

            device = "cpu"
            try:
                import ctranslate2
                if ctranslate2.get_cuda_device_count() > 0:
                    device = "cuda"
            except Exception:
                device = "cpu"

            if device == "cuda":
                try:
                    self._whisper = self._load_whisper("cuda", "int8")
                    self._whisper_device = "cuda"
                    return self._whisper
                except Exception:
                    self._whisper = None

            self._whisper = self._load_whisper("cpu", "int8")
            self._whisper_device = "cpu"
            return self._whisper

    def analyze_audio(self, pcm: np.ndarray, run_stt: bool = True) -> Dict[str, Any]:
        if pcm.size == 0:
            return {
                "duration_s": 0.0,
                "rms_db": -96.0,
                "peak_db": -96.0,
                "silence_ratio": 1.0,
                "per_second_db": [],
                "loud_events": [],
                "transcript": [],
                "stt_ran": False,
                "stt_device": self._whisper_device,
            }

        f = pcm.astype(np.float32) / 32768.0
        dur = pcm.size / float(TARGET_SR)
        overall_rms = _dbfs(float(np.sqrt(np.mean(f * f))))
        overall_peak = _dbfs(float(np.max(np.abs(f))))

        per_sec: List[Dict[str, Any]] = []
        silent_secs = 0
        loud_events: List[Dict[str, Any]] = []
        n_secs = max(1, int(math.ceil(dur)))
        for s in range(n_secs):
            seg = f[s * TARGET_SR : (s + 1) * TARGET_SR]
            if seg.size == 0:
                continue
            r_db = _dbfs(float(np.sqrt(np.mean(seg * seg))))
            p_db = _dbfs(float(np.max(np.abs(seg))))
            if r_db < SILENCE_THRESHOLD_DBFS:
                silent_secs += 1
            if p_db >= LOUD_EVENT_DBFS:
                loud_events.append({"t_offset_s": round(s - dur, 1), "peak_db": p_db})
            per_sec.append({"t_offset_s": round(s - dur, 1), "rms_db": r_db, "peak_db": p_db})

        silence_ratio = round(silent_secs / float(max(1, len(per_sec))), 2)

        transcript: List[Dict[str, Any]] = []
        stt_ran = False
        if run_stt and (overall_rms >= SILENCE_THRESHOLD_DBFS or overall_peak >= -30.0):
            try:
                model = self._ensure_whisper()
                segments, _ = model.transcribe(
                    f,
                    beam_size=1,
                    vad_filter=True,
                    language="en",
                )
                seg_list = list(segments)
                stt_ran = True
                for seg in seg_list:
                    txt = seg.text.strip()
                    if txt:
                        transcript.append({
                            "start": round(seg.start, 2),
                            "end": round(seg.end, 2),
                            "text": txt,
                        })
            except Exception as e:
                if self._whisper_device == "cuda":
                    # Retry once on CPU int8 (handles lazy cublas64_12.dll load failures)
                    try:
                        model = self._ensure_whisper(force_cpu=True)
                        segments, _ = model.transcribe(
                            f,
                            beam_size=1,
                            vad_filter=True,
                            language="en",
                        )
                        seg_list = list(segments)
                        stt_ran = True
                        transcript = []
                        for seg in seg_list:
                            txt = seg.text.strip()
                            if txt:
                                transcript.append({
                                    "start": round(seg.start, 2),
                                    "end": round(seg.end, 2),
                                    "text": txt,
                                })
                    except Exception as e2:
                        transcript = [{"start": 0.0, "end": 0.0, "text": f"[stt_error: {e2}]"}]
                else:
                    transcript = [{"start": 0.0, "end": 0.0, "text": f"[stt_error: {e}]"}]

        return {
            "duration_s": round(dur, 2),
            "rms_db": overall_rms,
            "peak_db": overall_peak,
            "silence_ratio": silence_ratio,
            "per_second_db": per_sec,
            "loud_events": loud_events,
            "transcript": transcript,
            "stt_ran": stt_ran,
            "stt_device": self._whisper_device,
        }

    # ------------------------------------------------------------------
    # Contact sheet builder (diff-aware sampling + crisp timestamp badges)
    # ------------------------------------------------------------------
    def _sample_frames(
        self,
        frames: List[Tuple[float, float, bytes, str]],
        target_count: int,
    ) -> List[Tuple[float, float, bytes, str]]:
        if len(frames) <= target_count:
            return frames
        if target_count <= 1:
            return [frames[-1]]

        # Divide into target_count buckets; keep the frame with highest visual diff per bucket
        # (ensures brief flashes / toasts / popups aren't skipped). Always anchor final frame.
        n = len(frames)
        selected: List[Tuple[float, float, bytes, str]] = []
        prev_thumb: Optional[np.ndarray] = None

        for b in range(target_count):
            start_i = int(b * n / target_count)
            end_i = int((b + 1) * n / target_count)
            bucket = frames[start_i : max(start_i + 1, end_i)]
            if b == target_count - 1:
                chosen = frames[-1]
            elif prev_thumb is None or len(bucket) == 1:
                chosen = bucket[0]
            else:
                best_score = -1.0
                chosen = bucket[-1]
                for cand in bucket:
                    try:
                        im = Image.open(io.BytesIO(cand[2])).convert("L").resize((64, 36))
                        arr = np.asarray(im, dtype=np.float32)
                        score = float(np.mean(np.abs(arr - prev_thumb)))
                        if score > best_score:
                            best_score = score
                            chosen = cand
                    except Exception:
                        continue
            selected.append(chosen)
            try:
                im = Image.open(io.BytesIO(chosen[2])).convert("L").resize((64, 36))
                prev_thumb = np.asarray(im, dtype=np.float32)
            except Exception:
                pass
        return selected

    def build_contact_sheet(
        self,
        frames: List[Tuple[float, float, bytes, str]],
        target_count: int = 6,
        max_width: int = 1536,
        quality: int = 78,
    ) -> Tuple[bytes, List[Dict[str, Any]]]:
        target_count = max(1, min(9, int(target_count)))
        if not frames:
            raise ValueError("no video frames captured")

        picked = self._sample_frames(frames, target_count)
        end_ts = picked[-1][0]

        if len(picked) <= 1:
            cols, rows = 1, 1
        elif len(picked) <= 2:
            cols, rows = 2, 1
        elif len(picked) <= 4:
            cols, rows = 2, 2
        elif len(picked) <= 6:
            cols, rows = 3, 2
        else:
            cols, rows = 3, 3

        tile_w = max(240, min(768, max_width // cols))
        tile_h = int(round(tile_w * 9.0 / 16.0))
        sheet = Image.new("RGB", (cols * tile_w, rows * tile_h), (12, 16, 22))
        draw = ImageDraw.Draw(sheet)
        font = _load_badge_font(size=max(14, tile_w // 26))

        timeline: List[Dict[str, Any]] = []
        for idx, (m_ts, w_ts, jpeg, fg) in enumerate(picked):
            r = idx // cols
            c = idx % cols
            x0, y0 = c * tile_w, r * tile_h
            im = Image.open(io.BytesIO(jpeg)).convert("RGB")
            im = im.resize((tile_w, tile_h), Image.Resampling.LANCZOS)
            sheet.paste(im, (x0, y0))

            rel_s = round(m_ts - end_ts, 1)
            label = f"{rel_s:.1f}s"
            bbox = draw.textbbox((0, 0), label, font=font)
            tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
            draw.rectangle([x0 + 6, y0 + 6, x0 + 14 + tw, y0 + 12 + th], fill=(8, 12, 18))
            draw.text((x0 + 10, y0 + 8), label, fill=(56, 232, 255), font=font)

            if fg:
                short_fg = fg if len(fg) <= 34 else fg[:31] + "..."
                draw.rectangle([x0 + 6, y0 + tile_h - th - 14, x0 + tile_w - 6, y0 + tile_h - 6], fill=(8, 12, 18))
                draw.text((x0 + 10, y0 + tile_h - th - 12), short_fg, fill=(220, 232, 240), font=font)

            timeline.append({"t_offset_s": rel_s, "wall_ts": round(w_ts, 2), "window": fg})

        out = io.BytesIO()
        sheet.save(out, format="JPEG", quality=quality)
        return out.getvalue(), timeline

    # ------------------------------------------------------------------
    # Optional MP4 export (NVENC with libx264 fallback)
    # ------------------------------------------------------------------
    def export_mp4(
        self,
        frames: List[Tuple[float, float, bytes, str]],
        pcm: np.ndarray,
    ) -> str:
        CLIP_DIR.mkdir(parents=True, exist_ok=True)
        prune_clips(max_age_s=MAX_CLIP_AGE_S, max_count=MAX_CLIPS - 1)
        ts_str = time.strftime("%Y%m%d_%H%M%S")
        out_path = CLIP_DIR / f"clip_{ts_str}.mp4"

        tmp_dir = Path(tempfile.mkdtemp(prefix="sense_mux_"))
        try:
            for i, (_m, _w, jpeg, _fg) in enumerate(frames):
                (tmp_dir / f"f_{i:04d}.jpg").write_bytes(jpeg)
            wav_path = tmp_dir / "audio.wav"
            has_audio = pcm.size > 0
            if has_audio:
                wav_path.write_bytes(_pcm_to_wav_bytes(pcm))

            dur = max(0.5, (frames[-1][0] - frames[0][0]) if len(frames) >= 2 else 1.0)
            in_fps = max(1.0, min(30.0, len(frames) / dur))
            vcodec = "h264_nvenc" if self._has_nvenc else "libx264"

            cmd = [
                "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                "-framerate", f"{in_fps:.3f}",
                "-i", str(tmp_dir / "f_%04d.jpg"),
            ]
            if has_audio:
                cmd += ["-i", str(wav_path)]
            cmd += ["-c:v", vcodec, "-pix_fmt", "yuv420p"]
            if vcodec == "libx264":
                cmd += ["-preset", "ultrafast", "-crf", "28"]
            if has_audio:
                cmd += ["-c:a", "aac", "-shortest"]
            cmd += [str(out_path)]

            res = subprocess.run(cmd, capture_output=True, text=True, timeout=20)
            if res.returncode != 0 and vcodec == "h264_nvenc":
                cmd = [
                    "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                    "-framerate", f"{in_fps:.3f}",
                    "-i", str(tmp_dir / "f_%04d.jpg"),
                ]
                if has_audio:
                    cmd += ["-i", str(wav_path)]
                cmd += ["-c:v", "libx264", "-preset", "ultrafast", "-crf", "28", "-pix_fmt", "yuv420p"]
                if has_audio:
                    cmd += ["-c:a", "aac", "-shortest"]
                cmd += [str(out_path)]
                subprocess.run(cmd, capture_output=True, text=True, timeout=20, check=True)
            return str(out_path)
        finally:
            shutil.rmtree(tmp_dir, ignore_errors=True)

    # ------------------------------------------------------------------
    # High-FPS live MP4 clip capture (ddagrab + NVENC / libx264 ultrafast + WASAPI audio)
    # ------------------------------------------------------------------
    def _record_loopback_pcm(self, duration_s: float) -> Tuple[np.ndarray, float]:
        """Record timeline-aligned system playback audio (WASAPI loopback) for duration_s.

        Always returns a zero-filled 16 kHz mono array of exact length duration_s * 16000
        with arriving chunks placed at their exact monotonic sample offset (even across silence).
        """
        total_samples = max(1, int(round(duration_s * TARGET_SR)))
        out = np.zeros(total_samples, dtype=np.int16)
        if pyaudio is None:
            return out, -96.0
        chunks: List[Tuple[float, np.ndarray]] = []
        pa = None
        stream = None
        stop_flag = False
        t_start = time.monotonic()
        try:
            pa = pyaudio.PyAudio()
            loopback = pa.get_default_wasapi_loopback()
            dev_idx = int(loopback["index"])
            channels = int(loopback["maxInputChannels"])
            src_rate = int(loopback["defaultSampleRate"])

            def _cb(in_data, _frame_count, _time_info, _status):
                if in_data and not stop_flag:
                    arr_m = time.monotonic()
                    pcm = _resample_to_16k_mono(in_data, channels, src_rate)
                    if pcm.size:
                        chunks.append((arr_m, pcm))
                return (None, pyaudio.paContinue if not stop_flag else pyaudio.paComplete)

            stream = pa.open(
                format=pyaudio.paInt16,
                channels=channels,
                rate=src_rate,
                frames_per_buffer=max(512, int(src_rate * 0.05)),
                input=True,
                input_device_index=dev_idx,
                stream_callback=_cb,
            )
            t_start = time.monotonic()
            stream.start_stream()
            time.sleep(max(0.2, duration_s))
            stop_flag = True
        except Exception:
            return out, -96.0
        finally:
            stop_flag = True
            if stream is not None:
                try:
                    stream.stop_stream()
                except Exception:
                    pass
                try:
                    stream.close()
                except Exception:
                    pass
            if pa is not None:
                try:
                    pa.terminate()
                except Exception:
                    pass

        t_end = t_start + duration_s
        for end_ts, chunk in chunks:
            if chunk.size == 0:
                continue
            chunk_dur = chunk.size / float(TARGET_SR)
            chunk_start = end_ts - chunk_dur
            if end_ts <= t_start or chunk_start >= t_end:
                continue
            ov_start = max(chunk_start, t_start)
            ov_end = min(end_ts, t_end)
            src_i = max(0, int(round((ov_start - chunk_start) * TARGET_SR)))
            dst_i = max(0, int(round((ov_start - t_start) * TARGET_SR)))
            n = min(int(round((ov_end - ov_start) * TARGET_SR)), chunk.size - src_i, total_samples - dst_i)
            if n > 0:
                out[dst_i : dst_i + n] = chunk[src_i : src_i + n]

        peak = float(np.max(np.abs(out.astype(np.float32)))) / 32768.0
        return out, _dbfs(peak)

    def grab_video_clip(
        self,
        seconds: float = 10.0,
        fps: int = 20,
        max_width: int = 960,
        include_audio: bool = True,
        mode: str = "replay",
    ) -> Dict[str, Any]:
        """Instant ShadowPlay replay (stream-copy from GPU .ts ring) OR forward live capture.

        Always reuses the active rolling WASAPI loopback buffer when sense_start() is running
        (never opens a duplicate loopback stream).
        """
        t_call = time.monotonic()
        seconds = max(1.0, min(30.0, float(seconds)))
        fps = max(1, min(30, int(fps)))
        max_width = max(320, min(1920, int(max_width)))
        if max_width % 2 != 0:
            max_width -= 1
        mode = str(mode or "replay").strip().lower()

        CLIP_DIR.mkdir(parents=True, exist_ok=True)
        prune_clips(max_age_s=MAX_CLIP_AGE_S, max_count=MAX_CLIPS - 1)
        ts_str = time.strftime("%Y%m%d_%H%M%S")
        ms_part = int((time.time() % 1.0) * 1000)
        out_path = CLIP_DIR / f"clip_{ts_str}_{ms_part:03d}.mp4"

        # -------- FAST PATH: 100% Pure-RAM ShadowPlay stream-copy replay --------
        if mode == "replay":
            with self._gop_lock:
                snap = list(self._gop_buf)
            if not snap and self._running:
                wait_end = time.monotonic() + 1.5
                while time.monotonic() < wait_end and not snap:
                    time.sleep(0.05)
                    with self._gop_lock:
                        snap = list(self._gop_buf)
            if snap:
                now_m = time.monotonic()
                now_w = time.time()
                cutoff_m = now_m - seconds
                chosen = [g for g in snap if g[1] >= cutoff_m]
                if not chosen:
                    chosen = snap
                mono_start = chosen[0][0]
                mono_end = chosen[-1][1]
                wall_start = now_w - (now_m - mono_start)
                wall_end = now_w - (now_m - mono_end)
                clip_dur = max(0.25, mono_end - mono_start)
                ts_bytes = b"".join(g[2] for g in chosen)

                tmp_dir = Path(tempfile.mkdtemp(prefix="sense_replay_"))
                try:
                    has_audio = False
                    peak_db = -96.0
                    wav_path = tmp_dir / "audio.wav"
                    if include_audio:
                        pcm = self._slice_audio_timeline(mono_start, mono_end)
                        if pcm.size > 0:
                            peak = float(np.max(np.abs(pcm.astype(np.float32)))) / 32768.0
                            peak_db = _dbfs(peak)
                            wav_path.write_bytes(_pcm_to_wav_bytes(pcm))
                            has_audio = True

                    cmd = [
                        "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                        "-f", "mpegts", "-i", "pipe:0",
                    ]
                    if has_audio:
                        cmd += ["-i", str(wav_path), "-c:v", "copy", "-c:a", "aac", "-b:a", "64k", "-shortest"]
                    else:
                        cmd += ["-c:v", "copy"]
                    cmd += ["-movflags", "+faststart", str(out_path)]

                    mres = subprocess.run(
                        cmd, input=ts_bytes, capture_output=True, timeout=10,
                        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
                    )
                    if mres.returncode == 0 and out_path.exists() and out_path.stat().st_size > 1000:
                        encode_ms = round((time.monotonic() - t_call) * 1000.0, 1)
                        size_mb = round(out_path.stat().st_size / (1024.0 * 1024.0), 3)
                        self.touch()
                        return {
                            "ok": True,
                            "mode": "replay",
                            "ring_mode": "pure_ram",
                            "path": str(out_path),
                            "duration_s": round(clip_dur, 2),
                            "encode_ms": encode_ms,
                            "fps": self._fps,
                            "gops": len(chosen),
                            "size_mb": size_mb,
                            "has_audio": has_audio,
                            "audio_peak_db": peak_db,
                            "video_backend": self._video_backend,
                            "video_codec": self._ring_codec,
                            "window_timeline": self._window_timeline_between(wall_start, wall_end),
                        }
                finally:
                    shutil.rmtree(tmp_dir, ignore_errors=True)

        # -------- FALLBACK / LIVE PATH: Forward capture for next `seconds` --------
        tmp_dir = Path(tempfile.mkdtemp(prefix="sense_clip_"))
        raw_video = tmp_dir / "video.mp4"
        target_kbps = max(400, min(2200, int((5.5 * 8192) / max(1.0, seconds))))
        reuse_ring_audio = bool(include_audio and self._audio_running)

        audio_holder: Dict[str, Any] = {"pcm": np.zeros(0, dtype=np.int16), "peak_db": -96.0}
        audio_thread: Optional[threading.Thread] = None
        if include_audio and not reuse_ring_audio:
            def _grab_audio() -> None:
                pcm, pdb = self._record_loopback_pcm(seconds)
                audio_holder["pcm"] = pcm
                audio_holder["peak_db"] = pdb
            audio_thread = threading.Thread(target=_grab_audio, daemon=True)
            audio_thread.start()

        window_timeline: List[Dict[str, Any]] = []
        stop_tl = threading.Event()
        t_start = time.monotonic()

        def _track_windows() -> None:
            last_w = None
            while not stop_tl.is_set():
                fg = _foreground_title()
                if fg != last_w:
                    window_timeline.append({"t_s": round(time.monotonic() - t_start, 2), "window": fg})
                    last_w = fg
                stop_tl.wait(0.25)

        tl_thread = threading.Thread(target=_track_windows, daemon=True)
        tl_thread.start()

        def _build_capture_cmd(backend: str, vcodec: str) -> List[str]:
            if backend == "ddagrab":
                cmd = [
                    "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                    "-f", "lavfi",
                    "-i", f"ddagrab=framerate={fps}:draw_mouse=1",
                    "-t", f"{seconds:.2f}",
                    "-vf", f"hwdownload,format=bgra,scale='min({max_width},iw)':-2",
                ]
            else:
                cmd = [
                    "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                    "-f", "gdigrab",
                    "-framerate", str(fps),
                    "-draw_mouse", "1",
                    "-i", "desktop",
                    "-t", f"{seconds:.2f}",
                    "-vf", f"scale='min({max_width},iw)':-2",
                ]
            cmd += ["-c:v", vcodec, "-pix_fmt", "yuv420p"]
            if vcodec == "h264_nvenc":
                cmd += ["-preset", "p1", "-b:v", f"{target_kbps}k", "-maxrate", f"{int(target_kbps * 1.3)}k", "-bufsize", f"{target_kbps * 2}k"]
            else:
                cmd += ["-preset", "ultrafast", "-crf", "28", "-maxrate", f"{int(target_kbps * 1.3)}k", "-bufsize", f"{target_kbps * 2}k"]
            cmd += [str(raw_video)]
            return cmd

        used_backend = ""
        used_codec = ""
        try:
            attempts: List[Tuple[str, str]] = []
            if self._has_ddagrab:
                if self._has_nvenc:
                    attempts.append(("ddagrab", "h264_nvenc"))
                attempts.append(("ddagrab", "libx264"))
            if self._has_gdigrab:
                if self._has_nvenc:
                    attempts.append(("gdigrab", "h264_nvenc"))
                attempts.append(("gdigrab", "libx264"))

            timeout_s = max(15.0, seconds + 15.0)
            for backend, codec in attempts:
                res = subprocess.run(
                    _build_capture_cmd(backend, codec), capture_output=True, text=True, timeout=timeout_s,
                    creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
                )
                if res.returncode == 0 and raw_video.exists() and raw_video.stat().st_size > 1000:
                    used_backend = backend
                    used_codec = codec
                    break

            t_end = time.monotonic()
            stop_tl.set()
            tl_thread.join(timeout=1.0)
            if audio_thread is not None:
                audio_thread.join(timeout=seconds + 2.0)

            if not used_backend:
                return {"ok": False, "error": "ffmpeg video capture failed on all backends"}

            if reuse_ring_audio:
                pcm = self._slice_audio_timeline(t_start, t_end)
                peak = float(np.max(np.abs(pcm.astype(np.float32)))) / 32768.0 if pcm.size else 0.0
                audio_holder["pcm"] = pcm
                audio_holder["peak_db"] = _dbfs(peak)

            pcm = audio_holder["pcm"]
            has_audio = bool(include_audio and pcm.size > 0)
            if has_audio:
                wav_path = tmp_dir / "audio.wav"
                wav_path.write_bytes(_pcm_to_wav_bytes(pcm))
                mux_cmd = [
                    "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
                    "-i", str(raw_video),
                    "-i", str(wav_path),
                    "-c:v", "copy",
                    "-c:a", "aac", "-b:a", "64k",
                    "-shortest",
                    "-movflags", "+faststart",
                    str(out_path),
                ]
                mres = subprocess.run(
                    mux_cmd, capture_output=True, text=True, timeout=15,
                    creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
                )
                if mres.returncode != 0 or not out_path.exists():
                    shutil.copy2(raw_video, out_path)
                    has_audio = False
            else:
                shutil.copy2(raw_video, out_path)

            size_mb = round(out_path.stat().st_size / (1024.0 * 1024.0), 3)
            actual_dur = round(t_end - t_start, 2)
            encode_ms = round((time.monotonic() - t_call) * 1000.0, 1)
            self.touch()
            return {
                "ok": True,
                "mode": "live",
                "path": str(out_path),
                "duration_s": actual_dur,
                "encode_ms": encode_ms,
                "fps": fps,
                "max_width": max_width,
                "size_mb": size_mb,
                "has_audio": has_audio,
                "audio_peak_db": audio_holder["peak_db"],
                "video_backend": used_backend,
                "video_codec": used_codec,
                "window_timeline": window_timeline,
            }
        finally:
            stop_tl.set()
            shutil.rmtree(tmp_dir, ignore_errors=True)
