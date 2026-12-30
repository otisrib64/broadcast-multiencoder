"""Shared acceptance checks for live programs and their recordings."""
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

FRAME_MS: Final[dict[bool, float]] = {False: 1001 / 60, True: 1001 / 30}
AAC_FRAME_MS: Final[float] = 1024 / 48
FLV_ROUNDING_MS: Final[float] = 1.0
MUXRATE_KBPS: Final[dict[int, int]] = {8: 8000, 16: 9000}
MAX_PCR_GAP_MS: Final[float] = 100.0
BLACK_LUMA: Final[float] = 20.0
SILENCE_DB: Final[float] = -80.0
MAX_SWITCH_SKEW_S: Final[float] = 0.1


class Report:
    def __init__(self) -> None:
        self.lines: list[str] = []
        self.failed = False

    def check(self, label: str, ok: bool, detail: object = "") -> None:
        self.failed |= not ok
        self.lines.append(f"  [{'PASS' if ok else 'FAIL'}] {label}" + (f": {detail}" if detail != "" else ""))

    def info(self, label: str, detail: object) -> None:
        self.lines.append(f"  [info] {label}: {detail}")


def check_transport(report: Report, capture: Path, channels: int = 8) -> None:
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
    """The output never skips: one frame period between consecutive units, start to end."""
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
    """A keyframe out of turn takes bits from the pictures around it."""
    packets = json.loads(subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60).stdout)["packets"]
    times = [float(packet["pts_time"]) for packet in packets if "K" in packet["flags"]]
    steps = [later - earlier for earlier, later in zip(times, times[1:])]
    report.check(f"{name}: regular keyframes", max(steps) - min(steps) < 0.02, f"every {min(steps):.2f} to {max(steps):.2f} s")


def check_codec(report: Report, name: str, capture: Path, codec: str) -> None:
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60)
    found = json.loads(result.stdout)["streams"][0]["codec_name"]
    report.check(f"{name}: codec", found == {"h265": "hevc"}.get(codec, codec), found)


def check_scan(report: Report, capture: Path, interlaced: bool) -> None:
    """Fields woven into progressive frames look like success to every other check."""
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-read_intervals", "%+2",
         "-show_entries", "stream=profile:frame=interlaced_frame", "-of", "json", str(capture)],
        capture_output=True, text=True, check=True, timeout=60)
    decoded = json.loads(result.stdout)
    flags = {frame["interlaced_frame"] for frame in decoded["frames"]}
    report.check("SRT: scan type", flags == {int(interlaced)},
                 f"{'interlaced' if interlaced else 'progressive'} expected, profile {decoded['streams'][0]['profile']}")


def check_channels(report: Report, name: str, capture: Path, expected: dict) -> None:
    path = capture.with_suffix(".expected.json")
    path.write_text(json.dumps(expected))
    ok, output = run_tool("analyze_channels.py", str(capture), str(path))
    report.check(f"{name}: channel identity and level", ok, "" if ok else f"\n{output}")


def measure_offsets(capture: Path, beep_position: int = 0) -> list[float]:
    path = capture.with_suffix(".sync.json")
    _, output = run_tool("measure_sync.py", str(capture), "--json", str(path),
                         "--position", str(beep_position))
    if not path.exists():
        raise CheckFailed(f"measure sync: {output}")
    return [pair["offset_ms"] for pair in json.loads(path.read_text())["pairs"]]


def check_sync(report: Report, name: str, capture: Path, interlaced: bool = False, added_ms: float = 0,
               beep_position: int = 0) -> None:
    """The recorded feed itself measures 0 ms, so any offset is the engine's: frame lock moves
    the picture by at most 0.75 frame, the audio servo settles within 2 ms, and the meter resolves 1 ms."""
    offsets = [o - added_ms for o in measure_offsets(capture, beep_position)]
    worst = max((abs(o) for o in offsets), default=float("inf"))
    detail = f"{len(offsets)} markers, error {min(offsets, default=0):+.1f}..{max(offsets, default=0):+.1f} ms"
    report.check(f"{name}: A/V sync ({added_ms:+.0f} ms requested)",
                 len(offsets) >= 3 and worst < FRAME_MS[interlaced], detail)


def _levels(capture: Path, stream: str, option: str, graph: str, key: str) -> list[tuple[float, float]]:
    command = ["ffmpeg", "-nostdin", "-v", "info", "-copyts", "-i", str(capture), "-map", stream, option, graph, "-f", "null", "-"]
    log = subprocess.run(command, capture_output=True, text=True, timeout=60, check=True).stderr
    return [(float(at), float(level)) for at, level in re.findall(rf"pts_time:([\d.]+).*?\n.*?{key}=(\S+)", log)]


def _live_spans(levels: list[tuple[float, float]], threshold: float) -> list[tuple[float, float]]:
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
    """Spans of live picture, read from the content itself.

    A longer delay or a buffer going on puts silence of that length, `pause_s`, into the sound.

    Sound must come up with the picture. On a loss it falls silent first, by design:
    the last frame is held until the failover is confirmed.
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
    """Starts receivers and engine; returns the SRT capture."""
    rig.start_rtmp_server()
    capture = rig.start_srt_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    return capture


def position_mapping(destination: str, channels: Sequence[int]) -> dict:
    pairs = zip(channels[::2], channels[1::2])
    return {"id": destination, "tracks": [
        {side: [{"channel": channel, "gain_db": 0}] for side, channel in zip("LR", pair)} for pair in pairs]}


def check_tail(report: Report, name: str, capture: Path, expected: dict, window: str) -> None:
    """What was heard in the last seconds of a live capture."""
    luma = _luma(capture)
    end = _live_spans(luma, BLACK_LUMA)[-1][1] - luma[0][0]
    check_channels(report, name, cut(capture, end - 3.5, 3, window), expected)
