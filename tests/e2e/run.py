#!/usr/bin/env python3
"""End-to-end acceptance of bme-engine: real processes, real SRT/RTMP, real failures.

Usage: run.py [--encoder x264|openh264|nvenc] [--jobs N] [scenario...]
"""
from __future__ import annotations

import argparse
import functools
import json
import os
import re
import signal
import socket
import subprocess
import sys
import time
import traceback
from collections.abc import Callable, Sequence
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Final

from rig import (FULL_RANGE_COLOR, PASSPHRASE, STREAM_KEY, TOKEN, CheckFailed, Rig, cut, expected_mix, expected_positions,
                 expected_tracks, feed, feed_without_sound,
                 full_range_feed, latm_sound_feed, private_sound_feed, run_tool, stalled_track_feed, stray_picture_feed)
from stall_thread import stall, threads
from transport import aligned_audio, analyze_timeline, analyze_transport

BASE_PORT: Final[int] = 21000
PORTS_PER_SCENARIO: Final[int] = 10
FRAME_MS: Final[dict[bool, float]] = {False: 1001 / 60, True: 1001 / 30}
# At most 30 ms of round trip: SRT needs a window of 4 round trips, and the output has 120 ms.
BAD_NETWORK: Final[tuple[str, ...]] = ("--loss", "2", "--delay", "5", "--jitter", "10", "--cut-every", "5", "--cut", "30")
AAC_FRAME_MS: Final[float] = 1024 / 48
FLV_ROUNDING_MS: Final[float] = 1.0
STUCK_S: Final[float] = 20
# Longer than the engine follows the clock through, shorter than it waits before it hangs up.
LONG_STALL_S: Final[float] = 1.5
# 5 s to notice, 2 s to release what still answers.
MAX_STUCK_EXIT_S: Final[float] = 10
MUXRATE_KBPS: Final[dict[int, int]] = {8: 8000, 16: 9000}
MAX_PCR_GAP_MS: Final[float] = 100.0
# Past one GOP, so a keyframe-aligned cut never includes the switch itself.
SETTLE_S: Final[float] = 1.2
BLACK_LUMA: Final[float] = 20.0
SILENCE_DB: Final[float] = -80.0
MAX_SWITCH_SKEW_S: Final[float] = 0.1
MAX_UNEVEN_PACE_MS: Final[float] = 40.0
STALL_S: Final[float] = 0.15
# Below this, the disturbance never happened and the scenario proves nothing.
MIN_DISTURBANCE_MS: Final[float] = 70.0
# Without the buffer an undisturbed signal measures 54 to 59 ms, and one that waits for a sound track 250 to 300 ms.
MAX_UNBUFFERED_PACE_MS: Final[float] = 100.0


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


def baseline(rig: Rig, report: Report) -> None:
    """Starts without input, takes live, and validates every destination end to end."""
    capture = on_air(rig)
    rig.start_sender(12)
    report.info("sender start to live on air", f"{rig.wait_live():.2f} s")
    rig.wait_exit("sender", 25)
    finish(report, rig)
    check_transport(report, capture)
    check_codec(report, "SRT", capture, rig.codecs["SRT"])
    check_scan(report, capture, rig.output_interlaced)
    check_continuous(report, "SRT", capture, rig.output_interlaced)
    live_at, _ = live_spans(report, "SRT", capture)[0]
    live = cut(capture, live_at + SETTLE_S, 7, "live.ts")
    check_sync(report, "SRT", live, rig.output_interlaced)
    check_channels(report, "SRT", live, expected_tracks(4))
    recordings = rig.rtmp_recordings()
    report.check("RTMP: one unbroken session", len(recordings) == 1, f"{len(recordings)} recordings")
    for recording in recordings:
        check_codec(report, "RTMP", recording, rig.codecs["RTMP"])
        check_continuous(report, "RTMP", recording, rig.output_interlaced, rig.is_rtmp_dts_recomputed)
        live = cut(recording, live_at + SETTLE_S, 7, f"rtmp_live.{rig.recording}")
        check_sync(report, "RTMP", live, rig.output_interlaced)
        check_channels(report, "RTMP mix", live, expected_mix())


def growing_input(rig: Rig, report: Report) -> None:
    """The sender announces its audio tracks one by one; the connection must survive that."""
    capture = on_air(rig)
    rig.start_growing_sender(12)
    live_after = rig.wait_live(20)
    report.check("on air within 5 s", live_after < 5, f"{live_after:.2f} s")
    time.sleep(7)
    ended = rig.events("ingest_session_ended")
    report.check("one input session", not ended, "; ".join(event["reason"] for event in ended))
    finish(report, rig)
    check_continuous(report, "SRT", capture)
    # Sound is judged once every track is there: until then output track 1 changes source.
    luma = _luma(capture)
    pictures = [(start - luma[0][0], end - luma[0][0]) for start, end in _live_spans(luma, BLACK_LUMA)]
    report.check("SRT: live picture never interrupted", len(pictures) == 1, f"{len(pictures)} spans")
    grown = cut(capture, pictures[-1][1] - 3.5, 3, "grown.ts")
    check_channels(report, "SRT with every track", grown, expected_tracks(4))


def bad_network(rig: Rig, report: Report) -> None:
    """SRT must hide packet loss, jitter, reordering, and short cuts on both sides of the engine."""
    rig.start_network()
    baseline(rig, report)
    sessions = rig.events("ingest_session_ended")
    report.check("input ends only when the sender does", len(sessions) <= 1, f"{len(sessions)} sessions")
    failures = [e for e in rig.events("destination_state") if e["status"]["state"] == "reconnecting"]
    report.check("no destination reconnected", not failures, f"{len(failures)} reconnections")


def freeze_16ch(rig: Rig, report: Report) -> None:
    rig.config.write_text(rig.config.read_text().replace("freeze: null, ", "").replace(", audio: silence", ""))
    capture = on_air(rig)
    rig.start_sender(60)
    rig.wait_live()
    time.sleep(9)
    report.check("16 bus peaks", len(rig.status()["audio_peak_dbfs"]) == 16)
    rig.signal("sender", signal.SIGKILL)
    rig.wait_for(lambda: rig.status()["liveness"]["contingency_freeze_active"], 5, "freeze")
    report.check("default loss holds picture", not rig.status()["liveness"]["contingency_slate_active"])
    rig.start_sender(12)
    rig.wait_for(lambda: not rig.status()["liveness"]["contingency_freeze_active"], 10, "live after freeze")
    rig.wait_exit("sender", 20)
    finish(report, rig)
    check_transport(report, capture, channels=16)
    check_continuous(report, "SRT", capture, pairs=8)
    duration = float(subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(capture)], timeout=30))
    for label, start in [("before", 3), ("after", duration - 7)]:
        live = cut(capture, start, 6, f"{label}.ts")
        check_channels(report, label, live, expected_tracks(8))
        check_sync(report, label, live)


def long_stall(rig: Rig, report: Report) -> None:
    """The sender hangs and goes on in the same session: sound and picture must be together again at once."""
    rig.config.write_text(rig.config.read_text().replace("freeze: null, ", "").replace(", audio: silence", ""))
    capture = on_air(rig)
    rig.start_sender(31)
    rig.wait_live()
    time.sleep(4)
    rig.signal("sender", signal.SIGSTOP)
    time.sleep(LONG_STALL_S)
    rig.signal("sender", signal.SIGCONT)
    time.sleep(8)
    report.check("same session", rig.status()["liveness"]["ingest_sessions_total"] == 1)
    finish(report, rig)
    check_continuous(report, "SRT", capture)
    duration = float(subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(capture)], timeout=30))
    # From about 2 s after the stall.
    check_sync(report, "after the stall", cut(capture, duration - 6, 5.5, "after.ts"))


def late_sender(rig: Rig, report: Report, stall_s: float, catch_up_speed: float) -> None:
    """The sender stops and then catches up slowly, or never: the sound must not drift away from the picture."""
    rig.config.write_text(rig.config.read_text().replace("freeze: null, ", "").replace(", audio: silence", ""))
    capture = on_air(rig)
    rig.start_slow_sender(40, catch_up_speed)
    rig.wait_live()
    time.sleep(4)
    rig.signal("sender", signal.SIGSTOP)
    time.sleep(stall_s)
    rig.signal("sender", signal.SIGCONT)
    time.sleep(11)
    liveness = rig.status()["liveness"]
    report.check("same session", liveness["ingest_sessions_total"] == 1)
    report.check("input on air again", not liveness["contingency_freeze_active"])
    finish(report, rig)
    check_continuous(report, "SRT", capture)
    duration = float(subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(capture)], timeout=30))
    # From about 4 s after the stall: the slowest catch-up here takes 1.5 s.
    late = cut(capture, duration - 7, 6.5, "late.ts")
    check_sync(report, "after the stall", late)
    check_channels(report, "after the stall", late, expected_tracks(4))


def input_loss(rig: Rig, report: Report) -> None:
    """Kills the contribution encoder mid-stream; a new one arrives with a new timeline."""
    capture = on_air(rig)
    rig.start_sender(60)
    rig.wait_live()
    time.sleep(4)
    rig.signal("sender", signal.SIGKILL)
    slate = rig.wait_for(lambda: rig.status()["liveness"]["contingency_slate_active"], 5, "slate on air")
    report.check("slate on air after the configured 1 s", 0.7 <= slate <= 2.0, f"{slate:.2f} s after the kill")
    rig.start_sender(11)
    back = rig.wait_live()
    # 2 s to hang up on the dead sender, reconnection, first keyframe, 0.5 s confirmation.
    report.check("replacement sender on air within 5 s", back < 5, f"{back:.2f} s")
    rig.wait_exit("sender", 20)
    finish(report, rig)
    check_transport(report, capture)
    check_continuous(report, "SRT", capture)
    (_, lost_at), (recovered_at, _) = live_spans(report, "SRT", capture)
    report.info("slate on air", f"{recovered_at - lost_at:.2f} s")
    recovered = cut(capture, recovered_at + SETTLE_S, 6, "recovered.ts")
    check_sync(report, "SRT after recovery", recovered)
    check_channels(report, "SRT after recovery", recovered, expected_tracks(4))
    recordings = rig.rtmp_recordings()
    report.check("RTMP: session survives the input loss", len(recordings) == 1, f"{len(recordings)} recordings")
    for recording in recordings:
        check_continuous(report, "RTMP", recording)


def destination_loss(rig: Rig, report: Report) -> None:
    """Kills, then freezes, the RTMP server; the SRT destination must not notice."""
    capture = on_air(rig)
    rig.start_sender(30)
    rig.wait_live()
    time.sleep(2.5)  # The server opens its recording only after a full GOP.

    def rtmp_state(state: str) -> Callable[[], bool]:
        return lambda: rig.destination("rtmp")["state"]["state"] == state

    rig.signal("rtmp_server", signal.SIGKILL)
    detected = rig.wait_for(rtmp_state("reconnecting"), 5, "refused server detected")
    report.info("killed server detected", f"{detected:.2f} s")
    time.sleep(1)
    rig.start_rtmp_server()
    report.info("server back to streaming", f"{rig.wait_for(rtmp_state('streaming'), 10, 'rtmp back'):.2f} s")
    time.sleep(2.5)
    rig.signal("rtmp_server", signal.SIGSTOP)
    frozen = rig.wait_for(rtmp_state("reconnecting"), 15, "frozen server detected")
    report.check("frozen server detected by stall timeout", frozen < 12, f"{frozen:.2f} s")
    rig.signal("rtmp_server", signal.SIGCONT)
    report.info("unfrozen server to streaming", f"{rig.wait_for(rtmp_state('streaming'), 20, 'rtmp back'):.2f} s")
    time.sleep(3)
    srt = rig.destination("srt")
    report.check("SRT: no failure while RTMP was down", srt["failures_total"] == 0, srt["state"]["state"])
    finish(report, rig)
    check_transport(report, capture)
    check_continuous(report, "SRT", capture)
    if rig.codecs["SRT"] != rig.codecs["RTMP"]:  # Otherwise one encode serves both.
        check_keyframe_pace(report, "SRT", capture)
    recordings = rig.rtmp_recordings()
    report.check("RTMP: reconnected with a new session", len(recordings) >= 3, f"{len(recordings)} recordings")
    check_continuous(report, "RTMP last session", recordings[-1], is_dts_recomputed=rig.is_rtmp_dts_recomputed)


def operator_commands(rig: Rig, report: Report) -> None:
    """Drives every live command and checks its effect on the received signal."""
    capture = on_air(rig)
    code, _ = rig.request("POST", "/v1/command", {"command": "stop"}, program="another")
    report.check("wrong program rejected before stop", code == 409, code)
    code, _ = rig.request("GET", "/v1/status", token="wrong-token-wrong-token")
    report.check("API refuses a wrong token", code == 401, f"HTTP {code}")
    code, body = rig.request("POST", "/v1/command", {"command": "set_delays", "delays": {"video_ms": 99999, "audio_ms": 0}})
    report.check("API rejects an out-of-range delay", code == 422, f"HTTP {code} {body}")
    rig.start_sender(30)
    rig.wait_live()

    time.sleep(0.5)
    rig.command("set_delays", delays={"video_ms": 0, "audio_ms": 200})
    time.sleep(0.5)
    time.sleep(5)
    rig.command("set_delays", delays={"video_ms": 0, "audio_ms": 0})
    rig.command("set_contingency", mode="force_slate")
    time.sleep(2.5)
    rig.command("set_contingency", mode="auto")
    gain = {"destination_id": "rtmp", "track": 0, "input_channel": 5, "output_channel": 1, "gain_db": 0, "muted": True, "ramp_ms": 50}
    rig.command("set_gain", update=gain)
    rig.command("destination", id="srt", action="stop")
    rig.wait_for(lambda: rig.destination("srt")["state"]["state"] == "stopped", 5, "srt stopped")
    report.check("stopping SRT leaves RTMP on air", rig.destination("rtmp")["state"]["state"] == "streaming")
    time.sleep(5)
    finish(report, rig)

    _, slate_at = live_spans(report, "SRT", capture, audio_delay_s=0.2, pause_s=0.25)[0]
    delayed = cut(capture, slate_at - 4.5, 4.2, "delayed.ts")
    check_sync(report, "SRT with 200 ms audio delay", delayed, added_ms=200)
    recording = rig.rtmp_recordings()[0]
    recovered_at, _ = live_spans(report, "RTMP", recording, audio_delay_s=0.2, pause_s=0.25)[-1]
    muted = cut(recording, recovered_at + SETTLE_S, 3.5, "muted.ts")
    check_channels(report, "RTMP mix after muting channel 5", muted, expected_tracks(1))


def position_mapping(destination: str, channels: Sequence[int]) -> dict:
    pairs = zip(channels[::2], channels[1::2])
    return {"id": destination, "tracks": [
        {side: [{"channel": channel, "gain_db": 0}] for side, channel in zip("LR", pair)} for pair in pairs]}


def check_tail(report: Report, name: str, capture: Path, expected: dict, window: str) -> None:
    """What was heard in the last seconds of a live capture."""
    luma = _luma(capture)
    end = _live_spans(luma, BLACK_LUMA)[-1][1] - luma[0][0]
    check_channels(report, name, cut(capture, end - 3.5, 3, window), expected)


def audio_mapping(rig: Rig, report: Report) -> None:
    """Channels leave in another order with one command, and still do after a restart."""
    shuffled, swapped = (8, 3, 1, 6, 7, 2, 5, 4), (8, 3)
    capture = on_air(rig)
    rig.start_sender(30)
    rig.wait_live()
    time.sleep(SETTLE_S)
    wanted = [position_mapping("srt", shuffled), position_mapping("rtmp", swapped)]
    rig.command("set_audio_mapping", update={"destinations": wanted})
    broken = [position_mapping("rtmp", (1, 2)), position_mapping("srt", (9, 1, 1, 1, 1, 1, 1, 1))]
    code, body = rig.request("POST", "/v1/command", {"command": "set_audio_mapping", "update": {"destinations": broken}})
    report.check("API refuses a channel that does not exist", code == 422, body)
    saved = rig.wait_for(lambda: rig.status()["audio_mapping"]["storage"] == "saved", 5, "mapping saved")
    report.info("mapping on disk", f"{saved:.2f} s")
    report.check("API shows the mapping on air", rig.status()["audio_mapping"]["destinations"] == wanted)
    time.sleep(5)
    finish(report, rig)
    check_continuous(report, "SRT across the change", capture)
    check_tail(report, "SRT in the new order", capture, expected_positions(shuffled), "shuffled.ts")
    recording = rig.rtmp_recordings()[0]
    check_continuous(report, "RTMP across the change", recording)
    check_tail(report, "RTMP in the new order", recording, expected_positions(swapped), "rtmp_shuffled.ts")

    for name in ("sender", "srt_receiver"):
        rig.signal(name, signal.SIGKILL)
        rig.wait_exit(name, 5)
    capture = rig.start_srt_receiver("restarted.ts")
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    rig.start_sender(30)
    rig.wait_live()
    report.check("restart: the mapping comes back", rig.status()["audio_mapping"]["destinations"] == wanted)
    time.sleep(5)
    rig.command("reset_audio_mapping")
    time.sleep(5)
    finish(report, rig)
    live_at, _ = live_spans(report, "SRT after the restart", capture)[0]
    restored = cut(capture, live_at + SETTLE_S, 2.5, "restored.ts")
    check_channels(report, "SRT after the restart", restored, expected_positions(shuffled))
    check_tail(report, "SRT after going back to the file", capture, expected_tracks(4), "reset.ts")


def long_delay(rig: Rig, report: Report) -> None:
    """While a longer delay fills up nothing is sent; that must not look like a dead receiver."""
    on_air(rig)
    rig.start_sender(30)
    rig.wait_live()
    rig.command("set_delays", delays={"video_ms": 8000, "audio_ms": 0})
    time.sleep(6)
    before = {name: rig.destination(name)["bytes_sent_total"] for name in ("srt", "rtmp")}
    time.sleep(5)
    for name in ("srt", "rtmp"):
        destination = rig.destination(name)
        report.check(f"{name}: no failure while the delay fills up", destination["failures_total"] == 0, destination["state"])
        report.check(f"{name}: sending again afterwards", destination["bytes_sent_total"] > before[name])
    finish(report, rig)


def start_under_delay(rig: Rig, report: Report) -> None:
    """The delay is there from the start: a destination waits for its first picture for longer than a stall may last."""
    rig.config.write_text(rig.config.read_text() + "delays: { video_ms: 7000, audio_ms: 0 }\n")
    rig.start_rtmp_server()
    rig.start_srt_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp", timeout=20)
    time.sleep(3)
    for name in ("srt", "rtmp"):
        destination = rig.destination(name)
        report.check(f"{name}: on air at the first attempt", destination["failures_total"] == 0, destination)
    finish(report, rig)


def stray_timestamp(rig: Rig, report: Report) -> None:
    """One picture dated 10 s ahead must not take the place of all that come before it."""
    capture = on_air(rig)
    rig.start_sender(22, stray_picture_feed())
    rig.wait_live()
    rig.wait_exit("sender", 35)
    finish(report, rig)
    luma = _luma(capture)
    spans = _live_spans(luma, BLACK_LUMA)
    report.check("the picture stays on air", len(spans) == 1 and spans[0][1] - spans[0][0] > 15,
                 ", ".join(f"{start - luma[0][0]:.2f}-{end - luma[0][0]:.2f}" for start, end in spans))


def long_sound_delay(rig: Rig, report: Report) -> None:
    """Only the sound is held back: the picture goes on, over silence, until the sound arrives."""
    capture = on_air(rig)
    rig.start_sender(34)
    rig.wait_live()
    time.sleep(4)
    dropped = {name: rig.destination(name)["dropped_units_total"] for name in ("srt", "rtmp")}
    for delay_ms in (3000, 8000):
        rig.command("set_delays", delays={"video_ms": 0, "audio_ms": delay_ms})
        sent = []
        for _ in range(9):
            sent.append({name: rig.destination(name)["bytes_sent_total"] for name in ("srt", "rtmp")})
            time.sleep(1)
        for name in ("srt", "rtmp"):
            slowest = min(after[name] - before[name] for before, after in zip(sent, sent[1:]))
            report.check(f"{name}: sending through a sound delay of {delay_ms} ms", slowest > 0, f"slowest second {slowest} bytes")
    for name in ("srt", "rtmp"):
        destination = rig.destination(name)
        report.check(f"{name}: no reconnection and nothing dropped",
                     destination["failures_total"] == 0 and destination["dropped_units_total"] == dropped[name], destination)
    finish(report, rig)
    check_continuous(report, "SRT across both changes", capture, rig.output_interlaced)
    line = analyze_timeline(rig.rtmp_recordings()[0], "a:0")
    report.check("RTMP: uninterrupted sound across both changes", line.max_gap_ms <= AAC_FRAME_MS + FLV_ROUNDING_MS,
                 f"{line.max_gap_ms:.1f} ms")


def output_buffer(rig: Rig, report: Report) -> None:
    """The buffer goes on and off on air without pulling sound and picture apart."""
    capture = on_air(rig)
    too_short = {"command": "set_output_buffer", "output_buffer": {"enabled": True, "ms": 10}}
    code, body = rig.request("POST", "/v1/command", too_short)
    report.check("API refuses a buffer that is too short", code == 422, body)
    # With no input every unit comes at the last moment, which is what the hold is made for. The
    # shortest buffer leaves nothing to hide a hold that is too short.
    rig.command("set_output_buffer", output_buffer={"enabled": True, "ms": 20})
    time.sleep(7)  # The engine does not measure its first 5 s.
    on_slate = rig.status()["output_buffer"]
    report.check("on the slate: every unit left on time",
                 on_slate["lowest_margin_ms"] is not None and on_slate["late_units_total"] == 0, on_slate)
    rig.command("set_output_buffer", output_buffer={"enabled": False})
    rig.start_sender(30)
    rig.wait_live()
    time.sleep(2)
    before = rig.status()["output_buffer"]
    report.check("off by default, but measured", not before["enabled"] and before["swing_ms"] > 0, before)
    rig.command("set_output_buffer", output_buffer={"enabled": True})
    time.sleep(7)
    held = rig.status()["output_buffer"]
    report.check("on: every unit left on time", held["holding_ms"] > 0 and held["late_units_total"] == 0, held)
    rig.command("set_output_buffer", output_buffer={"enabled": False})
    time.sleep(7)
    for name in ("srt", "rtmp"):
        report.check(f"{name}: no reconnection", rig.destination(name)["failures_total"] == 0)
    finish(report, rig)
    live_at, live_end = live_spans(report, "SRT", capture, pause_s=0.4)[0]
    windows = {"on": (live_at + 4, "held.ts"), "off again": (live_end - 4.5, "released.ts")}
    for name, received in (("SRT", capture), ("RTMP", rig.rtmp_recordings()[0])):
        for selector in ("v:0", "a:0"):
            line = analyze_timeline(received, selector)
            report.check(f"{name}: {selector} in order while the buffer goes on and off", line.non_monotonic_dts == 0,
                         f"{line.non_monotonic_dts} regressions, longest gap {line.max_gap_ms:.0f} ms")
    for label, (start, window) in windows.items():
        live = cut(capture, start, 4, window)
        check_continuous(report, f"SRT with the buffer {label}", live, rig.output_interlaced)
        check_sync(report, f"SRT with the buffer {label}", live, rig.output_interlaced)


def freeze_sender(rig: Rig) -> None:
    rig.signal("sender", signal.SIGSTOP)
    time.sleep(STALL_S)
    rig.signal("sender", signal.SIGCONT)


def leave_alone(_rig: Rig) -> None:
    """The recording itself holds back one track."""
    time.sleep(STALL_S)


def hang_encoder(rig: Rig) -> None:
    targets = threads(rig.engine_process(), "encode0:src")
    if not targets:
        raise CheckFailed("no encoder thread found for stall test")
    for thread in targets:
        stall(thread, STALL_S)


def stuck_encoder(rig: Rig, report: Report) -> None:
    """An encoder that never returns must not keep the engine from ending, or no container would restart it."""
    on_air(rig)
    rig.start_sender(30)
    rig.wait_live()
    targets = threads(rig.engine_process(), "encode0:src")
    if not targets:
        raise CheckFailed("no encoder thread found for stall test")
    with ThreadPoolExecutor(len(targets)) as pool:
        stalls = [pool.submit(stall, thread, STUCK_S) for thread in targets]
        started = time.monotonic()
        code = rig.wait_exit("engine", STUCK_S + 10)
        ended = time.monotonic() - started
        for one in stalls:
            one.result()
    report.check("engine ends with an error", code != 0, f"code {code}")
    report.check("engine ends while its encoder is still stuck", ended < MAX_STUCK_EXIT_S, f"{ended:.1f} s")
    report.check("the log says why", any("stopped producing" in str(e.get("error")) for e in rig.events("release_stuck")))


def pace_through(rig: Rig, disturb: Callable[[Rig], None]) -> float:
    """Disturbs the signal five times; returns by how much the pace of the output changed, in ms."""
    started_ms = time.monotonic() * 1000
    for _ in range(5):
        time.sleep(1)
        disturb(rig)
    time.sleep(1)
    lateness = [arrived - pts for arrived, pts in rig.output_pictures() if arrived > started_ms]
    return max(lateness) - min(lateness)


def steady_pace(rig: Rig, report: Report, disturb: Callable[[Rig], None], signal_feed: Callable[[], Path] | None = None) -> None:
    """Whatever hangs for a moment changes the pace of the output, unless the buffer is on."""
    rig.start_rtmp_server()
    rig.start_pace_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    rig.start_sender(30, signal_feed() if signal_feed else None)
    rig.wait_live()
    time.sleep(3)
    exposed = pace_through(rig, disturb)
    report.check("the disturbance shows without the buffer", exposed > MIN_DISTURBANCE_MS, f"{exposed:.0f} ms uneven")
    rig.command("set_output_buffer", output_buffer={"enabled": True})
    time.sleep(3)
    held = pace_through(rig, disturb)
    status = rig.status()
    report.check("steady pace with the buffer", held < MAX_UNEVEN_PACE_MS, f"{held:.0f} ms uneven")
    report.check("nothing left late", status["output_buffer"]["late_units_total"] == 0, status["output_buffer"])
    dropped = status["liveness"]["ingest_frames_dropped_total"]
    report.check("no frame missed its slot", dropped == 0, f"{dropped} frames")
    finish(report, rig)


def lost_sound(rig: Rig, report: Report) -> None:
    """Sound that stops under a live picture raises an alarm, for all tracks or for one, and clears it."""
    signal_feed = feed_without_sound("lost-sound", {"start_s": 6, "end_s": 11}, {"start_s": 16, "end_s": 21, "index": 1})
    capture = on_air(rig)
    rig.start_sender(27, signal_feed)
    rig.wait_live()
    def alarms() -> list[list[int]]:
        return [event["missing_tracks"] for event in rig.events("input_sound")]
    def health() -> str:
        return rig.status()["ingest_health"]["status"]
    report.check("healthy with every track", health() == "locked" and not alarms(), alarms())
    rig.wait_for(lambda: len(alarms()) >= 1, 12, "alarm for all tracks")
    report.check("degraded while the picture goes on", health() == "degraded" and not rig.status()["liveness"]["contingency_slate_active"],
                 rig.status()["ingest_health"])
    rig.wait_for(lambda: health() == "locked", 8, "sound back")
    rig.wait_for(lambda: alarms()[-1] == [1], 12, "alarm for one track")
    rig.wait_for(lambda: health() == "locked", 8, "track back")
    time.sleep(4)
    # Tracks go and return one by one; what counts is where each change ends.
    seen = alarms()
    report.check("every track was named, then only the second", [0, 1, 2, 3] in seen and seen[-2:] == [[1], []], seen)
    finish(report, rig)
    check_continuous(report, "SRT", capture)


def trickling_sound(rig: Rig, report: Report, silent_s: float) -> None:
    """A track that only sends a block now and then must not make the program wait for it."""
    signal_feed = feed_without_sound(f"trickling-sound-{silent_s}", {"start_s": 5, "end_s": 5 + silent_s, "index": 2},
                                     {"start_s": 5 + silent_s, "end_s": 20, "index": 2, "keep_every_s": 0.3})
    rig.start_rtmp_server()
    rig.start_pace_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    rig.start_sender(27, signal_feed)
    rig.wait_live()
    rig.wait_for(lambda: rig.events("input_sound"), 12, "track missed")
    time.sleep(2)
    late_before = rig.status()["liveness"]["ingest_audio_late_total"]
    uneven = pace_through(rig, leave_alone)
    report.check("steady pace through the trickle", uneven < MAX_UNBUFFERED_PACE_MS, f"{uneven:.0f} ms uneven")
    report.check("the track stays reported as missing", rig.status()["ingest_health"]["status"] == "degraded")
    rig.wait_for(lambda: rig.status()["ingest_health"]["status"] == "locked", 14, "track back")
    late = rig.status()["liveness"]["ingest_audio_late_total"] - late_before
    report.check("nothing else was lost", late == 0, f"{late} blocks late")
    finish(report, rig)


def private_sound(rig: Rig, report: Report) -> None:
    """A track that cannot be decoded is silent; the next language must not take its place."""
    signal_feed = private_sound_feed()
    capture = on_air(rig)
    rig.start_sender(16, signal_feed)
    rig.wait_live()
    time.sleep(6)
    peaks = rig.status()["audio_peak_dbfs"]
    heard = [channel for channel, peak in enumerate(peaks, 1) if peak > SILENCE_DB]
    report.check("only the channels of that track are silent", heard == [1, 2, 5, 6, 7, 8], heard)
    finish(report, rig)
    live_at, _ = live_spans(report, "SRT", capture)[0]
    for track, pair in ((0, (1, 2)), (2, (5, 6)), (3, (7, 8))):
        alone = capture.with_name(f"track{track}.ts")
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", "-ss", str(live_at + SETTLE_S + 1), "-i", str(capture), "-t", "3",
                        "-map", f"0:a:{track}", "-c", "copy", str(alone)], check=True, timeout=30)
        check_channels(report, f"SRT track {track + 1}", alone, expected_positions(pair))


def latm_sound(rig: Rig, report: Report) -> None:
    """AAC in LATM is decoded. It used to end the whole input, picture included, over and over."""
    signal_feed = latm_sound_feed()
    capture = on_air(rig)
    rig.start_sender(16, signal_feed)
    rig.wait_live()
    time.sleep(9)
    report.check("one input session", rig.status()["liveness"]["ingest_sessions_total"] == 1 and not rig.events("ingest_session_ended"))
    finish(report, rig)
    live_at, _ = live_spans(report, "SRT", capture)[0]
    check_channels(report, "SRT", cut(capture, live_at + SETTLE_S, 5, "live.ts"), expected_tracks(4))


def unmapped_sound(rig: Rig, report: Report) -> None:
    """A track that the audio map leaves out can hang without the program noticing."""
    config = re.sub(r"\{ track: (\d), channel", lambda found: f"{{ track: {int(found[1]) + 1}, channel", rig.config.read_text())
    rig.config.write_text(config)
    signal_feed = stalled_track_feed(index=0)
    rig.start_rtmp_server()
    rig.start_pace_receiver()
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    rig.start_sender(20, signal_feed)
    rig.wait_live()
    time.sleep(3)
    uneven = pace_through(rig, leave_alone)
    report.check("steady pace", uneven < MAX_UNBUFFERED_PACE_MS, f"{uneven:.0f} ms uneven")
    report.check("no alarm", not rig.events("input_sound"))
    finish(report, rig)


def failing_neighbour(rig: Rig, report: Report) -> None:
    """A listener whose port is taken must not cost the other destination its regular keyframes."""
    # Longer than the time between two attempts, or the extra keyframes would hide among the regular ones.
    rig.config.write_text(rig.config.read_text().replace("gop_frames: 60", "gop_frames: 120"))
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as taken:
        taken.bind(("0.0.0.0", rig.srt_port))
        rig.start_rtmp_server()
        rig.start_engine()
        rig.wait_streaming("rtmp")
        rig.start_sender(14)
        rig.wait_live()
        time.sleep(9)
        failures = rig.destination("srt")["failures_total"]
        report.check("the listener keeps failing", failures > 5, failures)
        finish(report, rig)
    check_keyframe_pace(report, "RTMP", rig.rtmp_recordings()[0])


def fade_through_mapping(rig: Rig, report: Report) -> None:
    """A new mapping for one destination leaves a fade of another alone."""
    fade_s = 4.0
    capture = on_air(rig)
    rig.start_sender(20)
    rig.wait_live()
    time.sleep(SETTLE_S)
    for channel in (1, 2):
        rig.command("set_gain", update={"destination_id": "srt", "track": 0, "input_channel": channel, "output_channel": channel,
                                        "gain_db": 0, "muted": True, "ramp_ms": round(fade_s * 1000)})
    time.sleep(0.4)
    rig.command("set_audio_mapping", update={"ramp_ms": 0, "destinations": [position_mapping("rtmp", (2, 1))]})
    time.sleep(fade_s + 1)
    finish(report, rig)
    levels = _levels(capture, "0:a:0", "-af",
                     "astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level", "RMS_level")
    loudest = max(level for _, level in levels)
    # A linear fade is 1 dB down after a tenth of its time.
    last_full = max(at for at, level in levels if level > loudest - 1)
    silent = min(at for at, level in levels if at > last_full and level < SILENCE_DB)
    report.check("the fade takes its time", abs(silent - last_full - 0.9 * fade_s) < 0.3, f"{silent - last_full:.2f} s")


def kept_off_air(rig: Rig, report: Report) -> None:
    """What the operator stopped stays stopped when the engine restarts, until the operator starts it."""
    def states() -> tuple[str, str]:
        return rig.destination("srt")["state"]["state"], rig.destination("rtmp")["state"]["state"]
    def restart() -> None:
        report.check("engine: clean exit", rig.stop_engine() == 0)
        rig.signal("srt_receiver", signal.SIGKILL)
        rig.wait_exit("srt_receiver", 5)
        rig.start_srt_receiver("restarted.ts")
        time.sleep(0.5)
        rig.start_engine()
    on_air(rig)
    rig.command("destination", id="rtmp", action="stop")
    rig.wait_for(lambda: states() == ("streaming", "stopped"), 5, "RTMP stopped")
    restart()
    rig.wait_streaming("srt")
    time.sleep(2)
    report.check("one destination stays off air", states() == ("streaming", "stopped"), states())
    rig.command("stop")
    rig.wait_for(lambda: states() == ("stopped", "stopped"), 5, "all stopped")
    restart()
    time.sleep(3)
    sent = [rig.destination(name)["bytes_sent_total"] for name in ("srt", "rtmp")]
    report.check("the whole program stays off air", states() == ("stopped", "stopped") and sent == [0, 0], (states(), sent))
    rig.command("destination", id="srt", action="reconnect")
    time.sleep(2)
    report.check("reconnect is not start", states() == ("stopped", "stopped"), states())
    rig.command("start")
    rig.wait_streaming("srt", "rtmp")
    restart()
    rig.wait_streaming("srt", "rtmp")
    finish(report, rig)


def crash_recovery(rig: Rig, report: Report) -> None:
    """After a crash the program comes back by itself, but never what the operator stopped."""
    def states() -> tuple[str, str]:
        return rig.destination("srt")["state"]["state"], rig.destination("rtmp")["state"]["state"]
    def crash() -> None:
        os.kill(rig.engine_process(), signal.SIGKILL)
        rig.wait_exit("engine", 10)
    def start_again(name: str) -> dict:
        rig.signal("srt_receiver", signal.SIGKILL)
        rig.wait_exit("srt_receiver", 5)
        rig.start_srt_receiver(name)
        time.sleep(0.5)
        rig.start_engine()
        return rig.status()["recovery"]
    def alarms() -> list[str]:
        return [alarm["code"] for alarm in rig.status()["alarms"]]

    on_air(rig)
    recovery = rig.status()["recovery"]
    report.check("first run", recovery == {"on_restart": "resume", "stops": "saved", "previous_run": {"result": "unknown"}}, recovery)
    crash()
    recovery = start_again("after_crash.ts")
    back = rig.wait_for(lambda: states() == ("streaming", "streaming"), 8, "back on air")
    report.check("comes back by itself", recovery["previous_run"] == {"result": "interrupted"}, f"{back:.2f} s, {recovery}")

    answer = rig.command("destination", id="rtmp", action="stop")
    crash()
    report.check("the answer to a stop comes after it is saved", answer["recovery"]["stops"] == "saved", answer["recovery"])
    start_again("after_stop.ts")
    rig.wait_streaming("srt")
    time.sleep(2)
    report.check("a crash right after a stop does not undo it", states() == ("streaming", "stopped"), states())

    crash()
    saved = Path(rig.state_dir) / "pgm1.stopped.json"
    saved.write_text("{")
    recovery = start_again("after_damage.ts")
    time.sleep(3)
    report.check("a damaged file holds everything off air", states() == ("stopped", "stopped"), states())
    report.check("and says so", recovery["stops"] == "failed" and "state_not_saved" in alarms(), (recovery, alarms()))
    report.check("the damaged file stays as evidence", saved.read_text() == "{")
    rig.command("destination", id="srt", action="start")
    rig.wait_streaming("srt")
    report.check("the operator decides again", states()[1] == "stopped" and rig.status()["recovery"]["stops"] == "saved", states())

    rig.command("start")
    rig.wait_streaming("srt", "rtmp")
    crash()
    rig.config.write_text(rig.config.read_text() + "\non_restart: stay_off_air\n")
    recovery = start_again("held.ts")
    time.sleep(3)
    report.check("waits for the operator when told to",
                 states() == ("stopped", "stopped") and recovery["on_restart"] == "stay_off_air", (states(), recovery))
    rig.command("start")
    rig.wait_streaming("srt", "rtmp")
    finish(report, rig)
    recovery = start_again("after_clean_exit.ts")
    report.check("knows a clean end", recovery["previous_run"] == {"result": "clean"}, recovery)
    report.check("engine: clean exit", rig.stop_engine() == 0)


def alarms_and_events(rig: Rig, report: Report) -> None:
    """Every loss and every return is an alarm and an event, with the right beginning, end, and place."""
    def alarms() -> set[tuple[str, str | None]]:
        return {(alarm["code"], alarm.get("destination")) for alarm in rig.status()["alarms"]}

    on_air(rig)
    rig.wait_for(lambda: ("input_lost", None) in alarms(), 5, "alarm before the first picture")
    rig.start_sender(60)
    rig.wait_live()
    rig.wait_for(lambda: alarms() == {("state_not_saved", None)}, 8, "alarms end")
    rig.wait_for(lambda: "input_srt" in rig.status() and "srt" in rig.destination("srt"), 5, "SRT connections measured")
    link = rig.status()["input_srt"]
    report.check("input connection", link["latency_ms"] >= 200 and link["packets_dropped"] == 0, link)
    report.check("RTMP has no SRT connection", "srt" not in rig.destination("rtmp"))

    lost_at = time.time() * 1000
    rig.signal("sender", signal.SIGKILL)
    rig.signal("rtmp_server", signal.SIGKILL)
    wanted = {("input_lost", None), ("not_live", None), ("destination_down", "rtmp")}
    late = rig.wait_for(lambda: wanted <= alarms(), 12, "alarms of the loss")
    began = {alarm["code"]: alarm["since_ms"] - lost_at for alarm in rig.status()["alarms"]}
    report.check("each says when it began", all(-100 < began[code] < 7000 for code, _ in wanted), f"{late:.2f} s, {began}")
    report.check("the other destination is well", ("destination_down", "srt") not in alarms())
    rig.wait_exit("rtmp_server", 5)
    rig.start_rtmp_server()
    rig.start_sender(30)
    rig.wait_live()
    rig.wait_for(lambda: not wanted & alarms(), 15, "alarms end")

    _, first = rig.request("GET", "/v1/events?limit=5")
    events, page = list(first["events"]), first
    while page["events"]:
        _, page = rig.request("GET", f"/v1/events?limit=5&run_id={page['run_id']}&after={page['next_after']}")
        events += page["events"]
    ids = [event["id"] for event in events]
    report.check("no event is lost or repeated between pages", ids == list(range(1, len(ids) + 1)), len(ids))
    logged = [event["operation"] for event in map(json.loads, filter(lambda line: line.startswith("{"), rig.engine_log.read_text().splitlines()))]
    kinds = [event["type"] for event in events]
    report.check("the events are the log", kinds == logged[:len(kinds)], len(logged))
    ends = {event["details"]["code"]: event["details"]["duration_ms"] for event in events if event["type"] == "alarm_cleared"}
    report.check("each end says how long it lasted", all(ends.get(code, 0) > 500 for code, _ in wanted), ends)
    _, other_run = rig.request("GET", "/v1/events?run_id=1&after=9")
    report.check("a reader of another run starts over", other_run["events"][0]["id"] == 1)

    _, config = rig.request("GET", "/v1/config")
    _, info = rig.request("GET", "/v1/info")
    report.check("configuration", config["destinations"][1]["key_env"] == "RTMP_KEY" and info["encoders"], info)
    shown = json.dumps([config, info, events, rig.status()])
    leaked = [name for name, secret in (("token", TOKEN), ("passphrase", PASSPHRASE), ("key", STREAM_KEY)) if secret in shown]
    report.check("no secret in any answer", not leaked, leaked or "")
    report.check("nothing without the token", rig.request("GET", "/v1/events", token="x" * 20)[0] == 401)
    finish(report, rig)


def waiting_peers(rig: Rig, report: Report) -> None:
    """A silent client must not keep the sender out, and a late receiver must get the present, not the past."""
    rig.start_rtmp_server()
    rig.start_engine()
    rig.wait_streaming("rtmp")
    rig.start_silent_client()
    time.sleep(1)
    rig.start_sender(31)
    report.info("sender on air behind a silent client", f"{rig.wait_live(15):.2f} s")
    time.sleep(4)
    waiting = rig.destination("srt")
    report.check("SRT: waiting for a receiver is not a failure",
                 waiting["failures_total"] == 0 and waiting["dropped_units_total"] == 0, waiting)
    for name in ("first.ts", "second.ts"):
        capture = rig.start_srt_receiver(name)
        time.sleep(3)
        rig.signal("srt_receiver", signal.SIGKILL)
        gone = rig.wait_for(lambda: rig.destination("srt")["state"]["state"] != "streaming", 8, "departure noticed")
        report.info(f"{name}: departure noticed", f"{gone:.2f} s")
        check_continuous(report, f"SRT {name}", capture)
        levels = _luma(capture)
        report.check(f"SRT {name}: received at once", levels[-1][0] - levels[0][0] > 1.5, f"{levels[-1][0] - levels[0][0]:.2f} s in 3 s")
    finish(report, rig)


def caller_input(rig: Rig, report: Report) -> None:
    """The engine calls the sender, which is absent at first and leaves later."""
    on_air(rig)
    time.sleep(8)
    rig.start_sender(30)
    # 2 s between attempts, 3 s for one to give up, first keyframe, 0.5 s confirmation.
    back = rig.wait_live(20)
    report.check("on air within 7 s of the sender appearing", back < 7, f"{back:.2f} s")
    rig.signal("sender", signal.SIGKILL)
    time.sleep(6)
    waits = [event["retry_ms"] for event in rig.events("ingest_session_ended")]
    report.check("never waits long to call again", waits and max(waits) <= 2000, waits)
    finish(report, rig)
    report.check("every thread ended in time", not rig.events("shutdown_incomplete"))


def full_range_input(rig: Rig, report: Report) -> None:
    """Full-range input leaves as limited range: relabeled only, it would look washed out or crushed."""
    capture = on_air(rig)
    rig.start_sender(8, full_range_feed())
    rig.wait_live()
    time.sleep(3)
    finish(report, rig)
    luma, blue, red = FULL_RANGE_COLOR
    expected = (16 + luma * 219 / 255, 128 + (blue - 128) * 224 / 255, 128 + (red - 128) * 224 / 255)
    shown = tuple(_levels(capture, "0:v:0", "-vf", f"signalstats,metadata=print:key=lavfi.signalstats.{key}", key)[-5][1]
                  for key in ("YAVG", "UAVG", "VAVG"))
    report.check("SRT: color in limited range", all(abs(s - e) <= 1.5 for s, e in zip(shown, expected)),
                 f"{shown}, expected {tuple(round(e, 1) for e in expected)}")


Scenario = tuple[Callable[[Rig, Report], None], dict[str, object]]


def scenarios(encoder: str) -> dict[str, Scenario]:
    # OpenH264 has no B-frames; only x264 encodes fields.
    bframes = 0 if encoder == "openh264" else 2
    available: dict[str, Scenario] = {
        "baseline_progressive": (baseline, {"bframes": bframes}),
        "freeze_16ch": (freeze_16ch, {"channels": 16, "bframes": bframes}),
        "long_stall": (long_stall, {}),
        "slow_catch_up": (functools.partial(late_sender, stall_s=1.5, catch_up_speed=2.0), {}),
        "lasting_delay": (functools.partial(late_sender, stall_s=0.6, catch_up_speed=1.0), {}),
        "input_loss": (input_loss, {"bframes": bframes}),
        "growing_input": (growing_input, {}),
        "clock_rollover": (baseline, {"has_rollover": True, "bframes": bframes}),
        "bad_network": (bad_network, {"network": BAD_NETWORK}),
        "destination_loss": (destination_loss, {}),
        "operator_commands": (operator_commands, {}),
        "audio_mapping": (audio_mapping, {"keeps_state": True}),
        "long_delay": (long_delay, {}),
        "long_sound_delay": (long_sound_delay, {}),
        "start_under_delay": (start_under_delay, {}),
        "stray_timestamp": (stray_timestamp, {}),
        "output_buffer": (output_buffer, {"bframes": bframes}),
        "uneven_sender": (functools.partial(steady_pace, disturb=freeze_sender), {}),
        "uneven_track": (functools.partial(steady_pace, disturb=leave_alone, signal_feed=stalled_track_feed), {}),
        "hanging_encoder": (functools.partial(steady_pace, disturb=hang_encoder), {}),
        "stuck_encoder": (stuck_encoder, {}),
        "lost_sound": (lost_sound, {}),
        "trickling_sound": (functools.partial(trickling_sound, silent_s=3), {}),
        "thinning_sound": (functools.partial(trickling_sound, silent_s=0), {}),
        "latm_sound": (latm_sound, {}),
        "unmapped_sound": (unmapped_sound, {}),
        "failing_neighbour": (failing_neighbour, {"is_output_listener": True}),
        "fade_through_mapping": (fade_through_mapping, {}),
        "private_sound": (private_sound, {}),
        "kept_off_air": (kept_off_air, {"keeps_state": True}),
        "crash_recovery": (crash_recovery, {"keeps_state": True}),
        "alarms_and_events": (alarms_and_events, {}),
        "waiting_peers": (waiting_peers, {"is_output_listener": True}),
        "caller_input": (caller_input, {"calls_sender": True}),
        "full_range_input": (full_range_input, {}),
    }
    available["baseline_deinterlaced"] = (baseline, {"interlaced": True, "deinterlace": True, "bframes": bframes})
    available["contribution_input"] = (
        baseline, {"interlaced": True, "deinterlace": True, "is_contribution": True, "bframes": bframes})
    if bframes:
        available["output_buffer_without_bframes"] = (output_buffer, {})
    if encoder == "nvenc":
        available["av1_and_h265"] = (baseline, {"srt_codec": "h265", "rtmp_codec": "av1", "bframes": bframes})
        available["av1_destination_loss"] = (destination_loss, {"rtmp_codec": "av1"})
        available["h265_over_rtmp"] = (baseline, {"rtmp_codec": "h265", "bframes": bframes})
        available["h265_destination_loss"] = (destination_loss, {"rtmp_codec": "h265", "bframes": bframes})
    if encoder == "x264":
        available["baseline_interlaced"] = (baseline, {"interlaced": True})
        available["output_buffer_interlaced"] = (output_buffer, {"interlaced": True, "bframes": bframes})
    return available


def run_scenario(index: int, name: str, scenario: Scenario, encoder: str) -> tuple[str, Report, float]:
    run, options = scenario
    report = Report()
    started = time.monotonic()
    try:
        with Rig(name, BASE_PORT + index * PORTS_PER_SCENARIO, encoder, **options) as rig:
            run(rig, report)
    except (CheckFailed, OSError, subprocess.SubprocessError, KeyError, IndexError, TypeError, ValueError):
        report.check("scenario completed", False, traceback.format_exc(limit=4))
    return name, report, time.monotonic() - started


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--encoder", choices=("x264", "openh264", "nvenc"), default="x264")
    parser.add_argument("--jobs", type=int, default=1, help="scenarios at once; each needs about 3 CPU cores")
    parser.add_argument("scenario", nargs="*")
    parser.add_argument("--skip-thread-stall", action="store_true")
    args = parser.parse_args()
    available = scenarios(args.encoder)
    if args.skip_thread_stall:
        del available["hanging_encoder"], available["stuck_encoder"], available["crash_recovery"]
    selected = args.scenario or list(available)
    unknown = set(selected) - set(available)
    if unknown:
        parser.error(f"unknown scenario {sorted(unknown)}; available: {sorted(available)}")
    for interlaced in {bool(available[name][1].get("interlaced")) for name in selected}:
        feed(interlaced)
    with ThreadPoolExecutor(args.jobs) as pool:
        futures = [pool.submit(run_scenario, i, name, available[name], args.encoder) for i, name in enumerate(selected)]
        results = [future.result() for future in futures]
    for name, report, seconds in results:
        print(f"{'FAIL' if report.failed else 'PASS'} {name} ({seconds:.0f} s)")
        print("\n".join(report.lines), flush=True)
    return 1 if any(report.failed for _, report, _ in results) else 0


if __name__ == "__main__":
    sys.exit(main())
