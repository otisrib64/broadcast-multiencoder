"""Run a test program with a sender and receivers on local ports.
Each scenario gets a directory for its configuration, recordings and logs.
Scenarios can reuse the same recorded input to save CPU time.
"""
from __future__ import annotations

import json
import os
import shlex
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Final

ROOT: Final[Path] = Path(__file__).resolve().parents[2]
TOKEN: Final[str] = "e2e-test-token-0123456789"
# CI uses smaller progressive pictures. Interlaced input stays at 1080 lines.
PROGRESSIVE_HEIGHT: Final[int] = int(os.environ.get("BME_E2E_HEIGHT", "1080"))
# A longer sender timeout cannot extend this recording.
FEED_SECONDS: Final[int] = 32
PASSPHRASE: Final[str] = "e2e-passphrase-42"
# UID/GID of the non-root `app` user inside `docker/Dockerfile.engine`.
IMAGE_USER_ID: Final[int] = 10001
# The log check looks for this test key.
STREAM_KEY: Final[str] = "e2e-secret-key"
# May be a whole command line, e.g. "docker run ... <image> bme-engine", to test a built image.
ENGINE_COMMAND: Final[list[str]] = shlex.split(os.environ.get("BME_ENGINE", "bme-engine"))

# Make `tests/media/channels.py` importable; `transport` resolves to `tests/e2e/transport.py`.
sys.path.insert(0, str(ROOT / "tests" / "media"))
from channels import create_channel  # noqa: E402
from transport import PTS_CYCLE, drop_sound, shift_timestamps, stall_sound_track, stray_picture  # noqa: E402


# The 33-bit MPEG clock wraps every 26.5 h; this feed wraps 6 s after it starts.
ROLLOVER_AFTER_S: Final[int] = 6


class CheckFailed(AssertionError):
    """Raised when a rig precondition, API command, or wait timeout fails."""
    pass


def program_yaml(encoder: str, interlaced: bool, deinterlace: bool, bframes: int, recovery_ms: int, calls_sender: bool,
                 srt_codec: str = "h264", rtmp_codec: str = "h264", channels: int = 8) -> str:
    """Describe one SRT input and two outputs, one SRT and one RTMP.
    For interlaced pictures the top set of alternating lines arrives first.
    """
    scan = "1080i5994" if interlaced else f"{PROGRESSIVE_HEIGHT}p5994"
    height = 1080 if interlaced and not deinterlace else PROGRESSIVE_HEIGHT
    fps, gop = ("30000/1001", 30) if interlaced and not deinterlace else ("60000/1001", 60)
    audio_map = "\n".join(
        f"    - {{ track: {n // 2}, channel: {n % 2}, to: {n + 1} }}" for n in range(channels)
    )
    def video_profile(codec: str) -> str:
        return f"""
    codec: {codec}
    encoder: {encoder}
    resolution: {height * 16 // 9}x{height}
    fps: {fps}
    interlaced: {"deinterlace" if deinterlace else "preserve"}
    rate_control: cbr
    bitrate_kbps: 6000
    vbv_buffer_ms: 1000
    gop_frames: {gop}
    preset: p5
    tune: hq
    bframes: {bframes}"""

    muxrate = 9000 if channels == 16 else 8000
    fixed = f"transport_bitrate_kbps: {muxrate}," if os.getenv("BME_TEST_FIXED_RATE") == "1" else ""
    # One encode serves both destinations when they take the same codec.
    profiles = "".join(f"\n  {codec}:{video_profile(codec)}" for codec in dict.fromkeys((srt_codec, rtmp_codec)))
    return f"""
config_version: 1
program: {{ id: pgm1, name: E2E }}
input:
  type: srt
  {"mode: caller" if calls_sender else "mode: listener"}
  {"url_env: IN_URL" if calls_sender else "port_env: IN_PORT"}
  passphrase_env: IN_PASS
  latency_ms: 200
  video: {{ format: {scan}, field_order: tff, color: bt709-limited }}
  audio_map:
{audio_map}
contingency: {{ freeze: null, failover_confirm_ms: 1000, recovery_confirm_ms: {recovery_ms}, recovery: automatic, audio: silence }}
video_profiles:{profiles}
destinations:
  - {{ id: srt, protocol: srt, url_env: SRT_URL, passphrase_env: SRT_PASS, video_profile: {srt_codec},
      audio_format: aac-{channels // 2}x2, {fixed}
      reconnect: {{ initial_backoff_ms: 500, max_backoff_ms: 2000 }} }}
  - id: rtmp
    protocol: {"rtmp" if rtmp_codec == "h264" else "ertmp"}
    url_env: RTMP_URL
    key_env: RTMP_KEY
    video_profile: {rtmp_codec}
    reconnect: {{ initial_backoff_ms: 500, max_backoff_ms: 2000 }}
    tracks:
      - {{ name: mix, codec: aac, bitrate_kbps: 192,
          L: [ {{ channel: 1, gain_db: 0 }}, {{ channel: 5, gain_db: -6 }} ], R: [ {{ channel: 2, gain_db: 0 }} ] }}
"""


def feed(interlaced: bool) -> Path:
    """Cache the test signal so encoding it live cannot slow down the engine."""
    height = 1080 if interlaced else PROGRESSIVE_HEIGHT
    path = Path(os.environ.get("BME_E2E_OUT", "out/e2e")).resolve() / f"feed-{height}{'i' if interlaced else 'p'}.ts"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        partial = path.with_suffix(".partial")
        subprocess.run(
            [sys.executable, "tests/media/sender.py", "--destination", f"file:{partial}",
             "--duration", str(FEED_SECONDS), "--format", "i" if interlaced else "p", "--height", str(height)],
            check=True, timeout=300, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        partial.rename(path)
    return path


def rollover_feed() -> Path:
    """Move the sender clock close to its 33-bit rollover."""
    source = feed(interlaced=False)
    path = source.with_name(f"{source.stem}-rollover.ts")
    if not path.exists():
        first = min(float(p["pts_time"]) for p in json.loads(subprocess.run(
            ["ffprobe", "-v", "error", "-read_intervals", "%+1", "-show_entries", "packet=pts_time", "-of", "json", str(source)],
            capture_output=True, text=True, check=True, timeout=60).stdout)["packets"] if "pts_time" in p)
        partial = path.with_suffix(".partial")
        partial.write_bytes(shift_timestamps(source.read_bytes(), PTS_CYCLE - round((first + ROLLOVER_AFTER_S) * 90_000)))
        partial.rename(path)
    return path


def stray_picture_feed() -> Path:
    """Caches a progressive feed with one video picture (after frame 480) dated 10 s ahead."""
    source = feed(interlaced=False)
    path = source.with_name(f"{source.stem}-stray-picture.ts")
    if not path.exists():
        partial = path.with_suffix(".partial")
        partial.write_bytes(stray_picture(source.read_bytes(), after_pictures=480, lead_s=10))
        partial.rename(path)
    return path


def stalled_track_feed(index: int = 3) -> Path:
    """Caches a progressive feed whose `index`-th audio track stalls 250 ms every 1.25 s."""
    source = feed(interlaced=False)
    path = source.with_name(f"{source.stem}-stalled-track-{index}.ts")
    if not path.exists():
        partial = path.with_suffix(".partial")
        # The sound is sent 125 ms ahead of its time: a shorter stall would not be heard.
        partial.write_bytes(stall_sound_track(source.read_bytes(), index=index, every_s=1.25, stall_s=0.25))
        partial.rename(path)
    return path


def feed_without_sound(name: str, *losses: dict[str, float | int]) -> Path:
    """Cache the recording with the requested audio outages."""
    source = feed(interlaced=False)
    path = source.with_name(f"{source.stem}-{name}.ts")
    if not path.exists():
        data = source.read_bytes()
        for loss in losses:
            data = drop_sound(data, **loss)
        partial = path.with_suffix(".partial")
        partial.write_bytes(data)
        partial.rename(path)
    return path


def private_sound_feed() -> Path:
    """The second track is AC-3 the European way (DVB-style descriptors via `+system_b`)."""
    return recoded_sound_feed("private-sound", "-c:a", "copy", "-c:a:1", "ac3", "-b:a:1", "192k", "-mpegts_flags", "+system_b")


def latm_sound_feed() -> Path:
    """Package AAC in LATM to exercise the alternate decoder path."""
    return recoded_sound_feed("latm-sound", "-c:a", "aac", "-b:a", "128k", "-mpegts_flags", "+latm")


def recoded_sound_feed(name: str, *options: str) -> Path:
    """Copies the first 20 s of video from the progressive feed and re-muxes 4 audio tracks with `options`."""
    source = feed(interlaced=False)
    path = source.with_name(f"{source.stem}-{name}.ts")
    if not path.exists():
        partial = path.with_suffix(".partial")
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-y", "-i", str(source), "-t", "20", "-map", "0:v:0", "-map", "0:a:0",
             "-map", "0:a:1", "-map", "0:a:2", "-map", "0:a:3", "-c:v", "copy", *options, "-f", "mpegts", str(partial)], check=True, timeout=60)
        partial.rename(path)
    return path


# Full-range brightness runs from 0 to 255. The output should map it to 16 through 235.
FULL_RANGE_COLOR: Final[tuple[int, int, int]] = (200, 100, 160)


def full_range_feed() -> Path:
    """Send one flat color marked as full range."""
    path = feed(interlaced=False).with_name("feed-full-range.ts")
    if not path.exists():
        luma, blue, red = FULL_RANGE_COLOR
        partial = path.with_suffix(".partial")
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i",
             f"color=c=gray:s=1280x720:r=60000/1001,format=yuv420p,geq=lum={luma}:cb={blue}:cr={red},"
             "setparams=range=pc:colorspace=bt709:color_primaries=bt709:color_trc=bt709",
             "-f", "lavfi", "-i", "sine=r=48000", "-t", "8", "-c:v", "libx264", "-preset", "ultrafast", "-bf", "0",
             "-g", "60", "-c:a", "aac", "-f", "mpegts", str(partial)], check=True, timeout=60)
        partial.rename(path)
    return path


def contribution_feed() -> Path:
    """A 10-bit interlaced source with color samples shared by two neighboring pixels."""
    source = feed(interlaced=True)
    path = source.with_name(f"{source.stem}-422-10bit.ts")
    if not path.exists():
        partial = path.with_suffix(".partial")
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-y", "-copyts", "-i", str(source), "-map", "0", "-c", "copy",
             "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv422p10le", "-b:v", "12M", "-g", "30",
             # `+ildct+ilme`: interlaced DCT/motion estimation; `tff=1`: top field first signaling.
             "-flags", "+ildct+ilme", "-x264-params", "tff=1", "-muxdelay", "0", "-f", "mpegts", str(partial)],
            check=True, timeout=300)
        partial.rename(path)
    return path


def cpu_times() -> tuple[int, int]:
    """Total and idle CPU ticks across the machine."""
    fields = [int(value) for value in Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]]
    return sum(fields), fields[3] + fields[4]


class Rig:
    """Keep one scenario's files, ports and processes together."""

    def __init__(self, name: str, port: int, encoder: str, *, interlaced: bool = False, deinterlace: bool = False,
                 bframes: int = 0, recovery_ms: int = 500, record_rtmp: bool = True,
                 network: Sequence[str] = (), has_rollover: bool = False, is_contribution: bool = False,
                 calls_sender: bool = False, is_output_listener: bool = False, keeps_state: bool = False,
                 srt_codec: str = "h264", rtmp_codec: str = "h264", channels: int = 8) -> None:
        self.dir = Path(os.environ.get("BME_E2E_OUT", "out/e2e")).resolve() / name
        self.dir.mkdir(parents=True, exist_ok=True)
        for stale in self.dir.rglob("*.*"):
            if stale.is_file():
                stale.unlink()
        self.in_port, self.srt_port, self.api_port, self.rtmp_port = port, port + 1, port + 2, port + 3
        self.record_rtmp = record_rtmp
        # Where the sender and the engine's SRT output connect: straight, or through a bad network.
        self.sender_port, self.output_port = (port + 4, port + 5) if network else (self.in_port, self.srt_port)
        self.network = network
        # At 120 ms plain SRT, with no engine, already loses packets on this network.
        self.output_latency_ms = 300 if network else 120
        self.has_rollover = has_rollover
        self.is_contribution = is_contribution
        self.calls_sender = calls_sender
        self.is_output_listener = is_output_listener
        self.state_dir = self._create_state_dir() if keeps_state else ""
        self.interlaced = interlaced
        self.output_interlaced = interlaced and not deinterlace
        self.config = self.dir / "program.yaml"
        self.config.write_text(program_yaml(encoder, interlaced, deinterlace, bframes, recovery_ms, calls_sender,
                                             srt_codec, rtmp_codec, channels))
        # MPEG-TS has no final mapping for AV1.
        self.recording = "mp4" if rtmp_codec == "av1" else "ts"
        self.codecs = {"SRT": srt_codec, "RTMP": rtmp_codec}
        # MediaMTX keeps only the PTS of H.265, and guesses the first three DTS of each recording.
        self.is_rtmp_dts_recomputed = rtmp_codec == "h265"
        self.processes: dict[str, subprocess.Popen[bytes]] = {}
        self.engine_log = self.dir / "engine.log"
        self.cpu_at_start = cpu_times()

    def _create_state_dir(self) -> str:
        state = self.dir / "state"
        state.mkdir(exist_ok=True)
        if os.geteuid() == 0:
            os.chown(state, IMAGE_USER_ID, IMAGE_USER_ID)
        return str(state)

    def __enter__(self) -> "Rig":
        return self

    def __exit__(self, *_exc: object) -> None:
        for process in self.processes.values():
            if process.poll() is None:
                process.send_signal(signal.SIGCONT)
                process.kill()
                process.wait(timeout=10)

    def _spawn(self, name: str, command: list[str], env: dict[str, str] | None = None) -> None:
        with open(self.dir / f"{name}.log", "ab") as log:
            self.processes[name] = subprocess.Popen(
                command, stdout=log, stderr=log, cwd=ROOT, env={**os.environ, **(env or {})}
            )

    def start_network(self) -> None:
        """Route both SRT connections through relays that delay or lose packets."""
        for name, listen, target in (("input_network", self.sender_port, self.in_port),
                                     ("output_network", self.output_port, self.srt_port)):
            self._spawn(name, [sys.executable, "tests/e2e/bad_network.py", str(listen), str(target), *self.network])

    def start_engine(self, *options: str) -> None:
        """Start the engine and wait up to 10 s for its status endpoint."""
        output = f"srt://:{self.srt_port}?latency={self.output_latency_ms}" if self.is_output_listener else (
            f"srt://127.0.0.1:{self.output_port}?mode=caller&latency={self.output_latency_ms}")
        env = {
            "IN_PORT": str(self.in_port), "IN_PASS": PASSPHRASE, "IN_URL": f"srt://127.0.0.1:{self.in_port}?mode=caller",
            "SRT_URL": output,
            "SRT_PASS": PASSPHRASE,
            "RTMP_URL": f"rtmp://127.0.0.1:{self.rtmp_port}/live", "RTMP_KEY": STREAM_KEY,
            "BME_API_TOKEN": TOKEN, "BME_STATE_DIR": self.state_dir,
        }
        command = [*ENGINE_COMMAND, "run", str(self.config), "--api-bind", f"127.0.0.1:{self.api_port}", *options]
        self._spawn("engine", command, env)
        self.wait_for(lambda: self.status() is not None, 10, "engine API up")

    def start_srt_receiver(self, capture: str = "srt.ts") -> Path:
        """Save the SRT output as a transport stream."""
        path = self.dir / capture
        self._spawn("srt_receiver", [
            "gst-launch-1.0", "-q", "srtsrc", f"uri=srt://127.0.0.1:{self.srt_port}?mode={'caller' if self.is_output_listener else 'listener'}",
            f"passphrase={PASSPHRASE}", f"latency={self.output_latency_ms}", "!", "filesink", f"location={path}", "buffer-mode=unbuffered",
        ])
        return path

    def start_pace_receiver(self) -> None:
        """Measure picture timing with a fixed 120 ms receive window."""
        uri = f"srt://127.0.0.1:{self.srt_port}?mode=listener&passphrase={PASSPHRASE}"
        self._spawn("pace_receiver", [sys.executable, "tests/e2e/pace.py", uri])

    def output_pictures(self) -> list[tuple[float, float]]:
        """Arrival and display times of received pictures, in ms."""
        lines = (self.dir / "pace_receiver.log").read_text().splitlines()
        pairs = [line.split() for line in lines[:-1]]
        return [(float(pair[0]), float(pair[1])) for pair in pairs if len(pair) == 2]

    def start_rtmp_server(self) -> None:
        """Start the local RTMP server with optional recording."""
        config = self.dir / "mediamtx.yml"
        config.write_text(f"""
rtmpAddress: 127.0.0.1:{self.rtmp_port}
rtsp: no
hls: no
webrtc: no
srt: no
moq: no
pathDefaults:
  record: {"yes" if self.record_rtmp else "no"}
  recordFormat: {"fmp4" if self.recording == "mp4" else "mpegts"}
  recordPath: {self.dir}/rtmp/%path/%Y-%m-%d_%H-%M-%S-%f
  recordPartDuration: 200ms
paths:
  all_others:
""")
        self._spawn("rtmp_server", ["mediamtx", str(config)])

    def rtmp_recordings(self) -> list[Path]:
        """List recorded RTMP segments in file name order."""
        return sorted(self.dir.glob(f"rtmp/**/*.{self.recording}"))

    def _input_uri(self) -> str:
        return f"srt://127.0.0.1:{self.sender_port}?mode={'listener' if self.calls_sender else 'caller'}&passphrase={PASSPHRASE}"

    def start_sender(self, seconds: float, source: Path | None = None) -> None:
        """Replay the chosen input for at most the requested number of seconds."""
        recorded = source or self._feed()
        self._spawn("sender", [sys.executable, "tests/e2e/replay.py", self._input_uri(), str(recorded), str(seconds)])

    def start_slow_sender(self, seconds: float, catch_up_speed: float) -> None:
        """After a pause, send at the requested multiple of normal speed."""
        self._spawn("sender", [sys.executable, "tests/e2e/catch_up.py", self._input_uri(), str(self._feed()),
                               str(seconds), str(catch_up_speed)])

    def _feed(self) -> Path:
        if self.is_contribution:
            return contribution_feed()
        return rollover_feed() if self.has_rollover else feed(self.interlaced)

    def start_silent_client(self) -> None:
        """Connect to the input without sending data."""
        self._spawn("silent_client", [sys.executable, "tests/e2e/silent_client.py", self._input_uri()])

    def start_growing_sender(self, seconds: float) -> None:
        """Introduce four stereo tracks in descending order of packet ID."""
        destination = f"srt://127.0.0.1:{self.sender_port}?mode=caller&passphrase={PASSPHRASE}"
        self._spawn("sender", [
            sys.executable, "tests/e2e/growing_sender.py", destination, str(PROGRESSIVE_HEIGHT), str(seconds)])

    def engine_process(self) -> int:
        """Find the engine process even when a wrapper launched it."""
        for folder in Path("/proc").glob("[0-9]*"):
            try:
                command = (folder / "cmdline").read_bytes().split(b"\0")
            except OSError:
                continue
            if command[0].endswith(b"bme-engine") and str(self.config).encode() in command:
                return int(folder.name)
        raise CheckFailed("no engine process")

    def signal(self, name: str, signum: int) -> None:
        self.processes[name].send_signal(signum)

    def cpu_busy(self) -> float:
        """Share of the machine in use since the scenario started."""
        (total, idle), (total_before, idle_before) = cpu_times(), self.cpu_at_start
        return 1 - (idle - idle_before) / max(1, total - total_before)

    def wait_exit(self, name: str, timeout: float) -> int:
        return self.processes[name].wait(timeout=timeout)

    def request(self, method: str, path: str, body: object = None, token: str = TOKEN, program: str = "pgm1") -> tuple[int, dict]:
        """Return the HTTP status code and decoded JSON."""
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.api_port}{path}", method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers={"X-BME-Program-Id": program, "Authorization": f"Bearer {token}", "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=3) as response:
                return response.status, json.loads(response.read())
        except urllib.error.HTTPError as error:
            return error.code, json.loads(error.read() or b"{}")

    def status(self) -> dict | None:
        """Return None on an I/O error. Invalid JSON still raises an error."""
        try:
            return self.request("GET", "/v1/status")[1]
        except OSError:
            return None

    def destination(self, name: str) -> dict:
        """Use the unknown state if status is unavailable or the name is missing."""
        status = self.status() or {"destinations": []}
        return next((d for d in status["destinations"] if d["id"] == name), {"state": {"state": "unknown"}})

    def command(self, command: str, **fields: object) -> dict:
        """Return the engine reply or raise CheckFailed for a non-200 status."""
        code, body = self.request("POST", "/v1/command", {"command": command, **fields})
        if code != 200:
            raise CheckFailed(f"command {command}: HTTP {code} {body}")
        return body

    def wait_for(self, condition: Callable[[], bool], timeout: float, label: str) -> float:
        """Poll every 50 ms. Return elapsed seconds or raise CheckFailed on timeout."""
        started = time.monotonic()
        while time.monotonic() - started < timeout:
            engine = self.processes.get("engine")
            if engine is not None and engine.poll() is not None:
                raise CheckFailed(f"{label}: engine exited with {engine.returncode}")
            if condition():
                return time.monotonic() - started
            time.sleep(0.05)
        raise CheckFailed(f"timeout after {timeout}s waiting for: {label}; status={self.status()}")

    def wait_streaming(self, *names: str, timeout: float = 8) -> None:
        """Allow each output up to timeout seconds to start streaming."""
        for name in names:
            self.wait_for(lambda n=name: self.destination(n)["state"]["state"] == "streaming",
                          timeout, f"{name} streaming")

    def wait_live(self, timeout: float = 15) -> float:
        """Return seconds waited for live video to replace a freeze or standby picture."""
        def is_live() -> bool:
            liveness = (self.status() or {}).get("liveness", {})
            return not (liveness.get("contingency_slate_active", True) or liveness.get("contingency_freeze_active"))

        return self.wait_for(is_live, timeout, "live on air")

    def stop_engine(self) -> int:
        """Allow ten seconds for shutdown after SIGTERM. Return the exit code."""
        self.signal("engine", signal.SIGTERM)
        return self.wait_exit("engine", 10)

    def events(self, operation: str) -> list[dict]:
        """Read log entries for one operation."""
        lines = self.engine_log.read_text().splitlines()
        parsed = [json.loads(line) for line in lines if line.startswith("{")]
        return [event for event in parsed if event.get("operation") == operation]


def expected_positions(channels: Sequence[int]) -> dict:
    """The program channel heard at each output position, two positions per track."""
    return {"tracks": [
        {"index": n // 2, "channels": [create_channel(channels[n]), create_channel(channels[n + 1])]}
        for n in range(0, len(channels), 2)
    ]}


def expected_tracks(pairs: int) -> dict:
    """Adjacent channels form stereo pairs, starting with channels 1 and 2."""
    return expected_positions(range(1, 2 * pairs + 1))


def expected_mix() -> dict:
    """Expect channel 1 plus quieter channel 5 on the left and channel 2 on the right."""
    left = create_channel(1)
    fifth = create_channel(5)["contributions"][0]
    left["contributions"].append({"freq_hz": fifth["freq_hz"], "gain_db": fifth["gain_db"] - 6})
    return {"tracks": [{"index": 0, "channels": [left, create_channel(2)]}]}


def run_tool(script: str, *args: str) -> tuple[bool, str]:
    """Allow a media check 120 s. Return success and combined output."""
    command = [sys.executable, f"tests/media/{script}", *args]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120, cwd=ROOT)
    return result.returncode == 0, (result.stdout + result.stderr).strip()


def cut(source: Path, start_s: float, seconds: float, name: str) -> Path:
    """Copy part of the recording without re-encoding.
    The cut can begin early at a picture that can start playback.
    An MP4 cut moves the picture against the sound by up to a frame, so it becomes Matroska.
    """
    target = source.with_name(name)
    if target.suffix == ".mp4":
        target = target.with_suffix(".mkv")
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", "-ss", str(start_s), "-i", str(source),
                    "-t", str(seconds), "-map", "0", "-c", "copy", str(target)], check=True, timeout=60)
    return target
