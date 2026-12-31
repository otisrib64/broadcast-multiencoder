"""Check a running program and the media recorded at its outputs.
The test picture flashes when the sound beeps. Each audio channel
has a different tone so a recording can reveal swapped channels.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import time
from collections.abc import Sequence
from pathlib import Path
from typing import Final

from rig import PASSPHRASE, STREAM_KEY, TOKEN, CheckFailed, Rig, cut, run_tool
from transport import aligned_audio, analyze_timeline, analyze_transport

# Nominal video frame period (ms) at 59.94 fps progressive and 29.97 fps interlaced.
FRAME_MS: Final[dict[bool, float]] = {False: 1001 / 60, True: 1001 / 30}
# Nominal AAC-LC frame period (ms): 1024 samples at 48 kHz (`crates/core/src/contracts.rs`).
AAC_FRAME_MS: Final[float] = 1024 / 48
# RTMP stores whole milliseconds, so adjacent frame intervals can differ by 1 ms.
FLV_ROUNDING_MS: Final[float] = 1.0
# Expected total stream rate in kbit/s for the fixed-rate test.
MUXRATE_KBPS: Final[dict[int, int]] = {8: 8000, 16: 9000}
# Maximum gap between sender clock marks (PCR). The soak test uses 40.5 ms.
MAX_PCR_GAP_MS: Final[float] = 100.0
# The test uses black as its standby picture. Brighter frames count as live.
BLACK_LUMA: Final[float] = 20.0
# Audio above this level counts as sound. Zero dBFS is full scale.
SILENCE_DB: Final[float] = -80.0
# How far apart sound and picture may switch, in seconds.
MAX_SWITCH_SKEW_S: Final[float] = 0.1


class Report:
    """Collects human-readable PASS/FAIL/info lines for one scenario run."""

    def __init__(self) -> None:
        self.lines: list[str] = []
        self.failed = False

    def check(self, label: str, ok: bool, detail: object = "") -> None:
        self.failed |= not ok
        self.lines.append(f"  [{'PASS' if ok else 'FAIL'}] {label}" + (f": {detail}" if detail != "" else ""))

    def info(self, label: str, detail: object) -> None:
        self.lines.append(f"  [info] {label}: {detail}")


def check_transport(report: Report, capture: Path, channels: int = 8) -> None:
    """Check packet numbering, clock gaps and frames arriving past their decode time.
    For fixed-rate output, compare the average rate with the requested rate.
    """
    ts = analyze_transport(capture)
    report.check("SRT: continuity counters", ts.continuity_errors == 0, f"{ts.continuity_errors} errors")
    pcr_ok = ts.pcr_regressions == 0 and ts.max_pcr_gap_ms <= MAX_PCR_GAP_MS
    report.check("SRT: PCR", pcr_ok, f"max gap {ts.max_pcr_gap_ms:.1f} ms, {ts.pcr_regressions} regressions")
    report.check("SRT: DTS or PTS at or after PCR", ts.timed_pes > 0 and ts.late_pes == 0, f"{ts.late_pes}/{ts.timed_pes} late")
    if os.getenv("BME_TEST_FIXED_RATE") != "1":
        return
    rate_ok = abs(ts.muxrate_kbps - MUXRATE_KBPS[channels]) < MUXRATE_KBPS[channels] * 0.001
    report.check("SRT: CBR muxrate", rate_ok, f"{ts.muxrate_kbps:.1f} kbps, {ts.null_ratio:.1%} null")


def check_continuous(report: Report, name: str, capture: Path, interlaced: bool = False,
                     is_dts_recomputed: bool = False, pairs: int = 4) -> None:
    """Check that frame times advance without gaps longer than a frame plus 1 ms.
    For SRT, also compare each sound track to the first.
    """
    limits = {"v:0": FRAME_MS[interlaced], "a:0": AAC_FRAME_MS}
    if name.startswith("SRT"):
        limits.update({f"a:{i}": AAC_FRAME_MS for i in range(1, pairs)})
    audio_reference = ()
    for selector, period_ms in limits.items():
        line = analyze_timeline(capture, selector, is_dts_recomputed and selector == "v:0")
        if selector == "a:0":
            audio_reference = line.timestamps
        elif selector.startswith("a:"):
            report.check(f"{name}: {selector} aligned with a:0", aligned_audio(audio_reference, line.timestamps),
                         f"end packet delta {len(line.timestamps) - len(audio_reference):+d}")
        ok = line.non_monotonic_dts == 0 and line.max_gap_ms <= period_ms + FLV_ROUNDING_MS
        report.check(f"{name}: uninterrupted {selector}", ok,
                     f"{line.packets} units, max step {line.max_gap_ms:.2f} ms, {line.non_monotonic_dts} regressions")


def check_keyframe_pace(report: Report, name: str, capture: Path) -> None:
    """Compare intervals between keyframes, where playback can start.
    Requires two or more. This checks regularity, not the intended interval.
    """
    packets = json.loads(subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60).stdout)["packets"]
    times = [float(packet["pts_time"]) for packet in packets if "K" in packet["flags"]]
    steps = [later - earlier for earlier, later in zip(times, times[1:])]
    report.check(f"{name}: regular keyframes", max(steps) - min(steps) < 0.02, f"every {min(steps):.2f} to {max(steps):.2f} s")


def check_codec(report: Report, name: str, capture: Path, codec: str) -> None:
    """Checks `v:0` `codec_name` matches `codec` (mapping `h265` to `hevc`)."""
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60)
    found = json.loads(result.stdout)["streams"][0]["codec_name"]
    report.check(f"{name}: codec", found == {"h265": "hevc"}.get(codec, codec), found)


def check_scan(report: Report, capture: Path, interlaced: bool) -> None:
    """Check the interlaced flag in the first two seconds of decoded video.
    Timing checks alone can miss a change in scan type.
    """
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-read_intervals", "%+2",
         "-show_entries", "stream=profile:frame=interlaced_frame", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60)
    decoded = json.loads(result.stdout)
    flags = {frame["interlaced_frame"] for frame in decoded["frames"]}
    report.check("SRT: scan type", flags == {int(interlaced)},
                 f"{'interlaced' if interlaced else 'progressive'} expected, profile {decoded['streams'][0]['profile']}")


def check_channels(report: Report, name: str, capture: Path, expected: dict) -> None:
    """Check which tones reach each output channel and how loud they are."""
    path = capture.with_suffix(".expected.json")
    path.write_text(json.dumps(expected))
    ok, output = run_tool("analyze_channels.py", str(capture), str(path))
    report.check(f"{name}: channel identity and level", ok, "" if ok else f"\n{output}")


def measure_offsets(capture: Path, beep_position: int = 0) -> list[float]:
    """Return beep time minus flash time in ms for matched pairs.
    Count channels from zero. A missing report raises CheckFailed.
    """
    path = capture.with_suffix(".sync.json")
    _, output = run_tool("measure_sync.py", str(capture), "--json", str(path),
                         "--position", str(beep_position))
    if not path.exists():
        raise CheckFailed(f"measure sync: {output}")
    return [pair["offset_ms"] for pair in json.loads(path.read_text())["pairs"]]


def check_sync(report: Report, name: str, capture: Path, interlaced: bool = False, added_ms: float = 0,
               beep_position: int = 0) -> None:
    """Require three or more pairs, each less than one frame from the requested delay.
    Positive delay means sound comes later.
    """
    offsets = [o - added_ms for o in measure_offsets(capture, beep_position)]
    worst = max((abs(o) for o in offsets), default=float("inf"))
    detail = f"{len(offsets)} markers, error {min(offsets, default=0):+.1f}..{max(offsets, default=0):+.1f} ms"
    report.check(f"{name}: A/V sync ({added_ms:+.0f} ms requested)",
                 len(offsets) >= 3 and worst < FRAME_MS[interlaced], detail)


def _levels(capture: Path, stream: str, option: str, graph: str, key: str) -> list[tuple[float, float]]:
    """Extracts `(pts_time_s, metric_value)` pairs from FFmpeg filter metadata stderr output."""
    command = ["ffmpeg", "-nostdin", "-v", "info", "-copyts", "-i", str(capture), "-map", stream, option, graph, "-f", "null", "-"]
    log = subprocess.run(command, capture_output=True, text=True, timeout=60, check=True).stderr
    return [(float(at), float(level)) for at, level in re.findall(rf"pts_time:([\d.]+).*?\n.*?{key}=(\S+)", log)]


def _live_spans(levels: list[tuple[float, float]], threshold: float) -> list[tuple[float, float]]:
    """Groups consecutive samples where `level > threshold` into `(start_s, end_s)` spans."""
    spans: list[tuple[float, float]] = []
    started: float | None = None
    for at, level in levels:
        if level > threshold and started is None:
            started = at
        elif level <= threshold and started is not None:
            spans.append((started, at))
            started = None
    if started is not None:
        spans.append((started, levels[-1][0]))
    return spans


def _luma(capture: Path) -> list[tuple[float, float]]:
    return _levels(capture, "0:v:0", "-vf", "signalstats,metadata=print:key=lavfi.signalstats.YAVG", "YAVG")


def _bridged(spans: list[tuple[float, float]], pause_s: float) -> list[tuple[float, float]]:
    joined: list[tuple[float, float]] = []
    for start, end in spans:
        if joined and start - joined[-1][1] <= pause_s:
            joined[-1] = (joined[-1][0], end)
        else:
            joined.append((start, end))
    return joined


def live_spans(report: Report, name: str, capture: Path, audio_delay_s: float = 0,
               pause_s: float = 0) -> list[tuple[float, float]]:
    """Return intervals of visible picture in seconds from the first picture or sound.
    Compare them with the first sound track, allowing pauses up to pause_s.
    """
    luma = _luma(capture)
    volume = _levels(capture, "0:a:0", "-af",
                     "astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level", "RMS_level")
    origin = min(luma[0][0], volume[0][0])
    video, audio = ([(start - origin, end - origin) for start, end in _live_spans(levels, threshold)]
                    for levels, threshold in ((luma, BLACK_LUMA), (volume, SILENCE_DB)))
    audio = _bridged(audio, pause_s)
    together = len(video) == len(audio) and all(
        abs(v[0] - a[0]) < MAX_SWITCH_SKEW_S and a[1] < v[1] + audio_delay_s + MAX_SWITCH_SKEW_S for v, a in zip(video, audio))
    shown, heard = (", ".join(f"{start:.2f}-{end:.2f}" for start, end in spans) for spans in (video, audio))
    report.check(f"{name}: sound comes up with the picture", together, f"picture {shown} s, sound {heard} s")
    return video


def finish(report: Report, rig: Rig) -> None:
    """Check for a clean shutdown and look for the test token, passphrase and key in the log."""
    status = rig.status() or {}
    report.info("engine", {k: status.get("liveness", {}).get(k) for k in (
        "ingest_frames_dropped_total", "audio_clipped_samples_total", "process_open_fds", "process_rss_bytes")})
    report.info("machine CPU in use", f"{rig.cpu_busy():.0%}")
    code = rig.stop_engine()
    report.check("engine: clean exit on SIGTERM", code == 0, f"code {code}")
    log = rig.engine_log.read_text()
    leaked = [name for name, secret in (("token", TOKEN), ("passphrase", PASSPHRASE), ("key", STREAM_KEY)) if secret in log]
    report.check("engine: no secret in logs", not leaked, leaked or "")
    time.sleep(0.5)


def on_air(rig: Rig) -> Path:
    """Wait for both outputs to stream and return the SRT recording path."""
    rig.start_rtmp_server()
    capture = rig.start_srt_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    return capture


def position_mapping(destination: str, channels: Sequence[int]) -> dict:
    """Builds a `set_audio_mapping` destination payload pairing 1-based `channels` as stereo L/R tracks."""
    pairs = zip(channels[::2], channels[1::2])
    return {"id": destination, "tracks": [
        {side: [{"channel": channel, "gain_db": 0}] for side, channel in zip("LR", pair)} for pair in pairs]}


def check_tail(report: Report, name: str, capture: Path, expected: dict, window: str) -> None:
    """Check three seconds of sound ending half a second before the last live picture."""
    luma = _luma(capture)
    end = _live_spans(luma, BLACK_LUMA)[-1][1] - luma[0][0]
    check_channels(report, name, cut(capture, end - 3.5, 3, window), expected)
