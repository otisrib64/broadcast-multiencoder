#!/usr/bin/env python3
"""Tests options together: every value of every option meets every value of the others at least once.

Usage: combinations.py [--jobs N] [--sources DIR] [--only TEXT] [--list]

Needs NVENC. DIR may hold real footage, which is never committed:
  bunny.*  any progressive video
  match.*  1080i59.94 with one audio stream of 8 channels, one microphone each
Without a file, the test pattern takes its place.
"""
from __future__ import annotations

import argparse
import functools
import itertools
import json
import math
import os
import subprocess
import sys
import threading
import time
import traceback
from collections.abc import Sequence
from concurrent.futures import ThreadPoolExecutor
from dataclasses import astuple, dataclass, fields
from fractions import Fraction
from pathlib import Path
from typing import Final

import numpy as np

from rig import ROOT, CheckFailed, Rig, cut, expected_mix, expected_positions
from run import (AAC_FRAME_MS, BLACK_LUMA, FLV_ROUNDING_MS, SETTLE_S, Report, _live_spans, _luma, check_channels,
                 check_codec, finish, measure_offsets, on_air, position_mapping)
from transport import analyze_timeline, analyze_transport

sys.path.insert(0, str(ROOT / "tests" / "media"))
from channels import CHANNEL_FREQUENCIES_HZ, TONE_VOLUME_LINEAR  # noqa: E402

# Starting port for case 0; each case consumes a block of 10 consecutive ports.
BASE_PORT: Final[int] = 23000
# Duration (s) of each generated synthetic or footage-backed test feed.
FEED_SECONDS: Final[int] = 18
# Audio sample rate (Hz) across all generated feeds and decoded comparisons.
SAMPLE_RATE: Final[int] = 48_000
# Exact NTSC 59.94 fps frame/field rate (frames per second).
NTSC: Final[Fraction] = Fraction(60_000, 1001)
# Pictures per second of the program: the field rate when the input is interlaced.
FORMATS: Final[dict[str, Fraction]] = {
    "1080p5994": NTSC, "1080i5994": NTSC, "1080p50": Fraction(50), "1080i50": Fraction(50),
    "1080p2997": NTSC / 2, "1080p25": Fraction(25), "720p5994": NTSC, "720p50": Fraction(50),
}
# Target 1-based channel permutations tested for `order == "shuffled"`, keyed by channel count.
SHUFFLED: Final[dict[int, tuple[int, ...]]] = {
    8: (8, 3, 1, 6, 7, 2, 5, 4),
    16: (16, 3, 9, 6, 12, 2, 5, 14, 1, 11, 4, 15, 8, 10, 7, 13),
}
# Target 1-based stereo channel permutation applied to the RTMP output when shuffled.
SHUFFLED_STEREO: Final[tuple[int, int]] = (8, 3)
# Start offset (s) into optional real footage files where each source has a bright, busy picture.
SOURCE_START_S: Final[dict[str, int]] = {"bunny": 0, "match": 0}


@dataclass(frozen=True)
class Case:
    """One pairwise test configuration across picture source, format, audio, delays, codecs, and buffer."""

    picture: str
    format: str
    channels: int
    order: str
    delays: tuple[int, int]
    codecs: tuple[str, str]
    bframes: int
    output: str
    buffer: str = "off"
    on_loss: str = "slate"

    @property
    def name(self) -> str:
        """Stable hyphen-joined identifier used for directory names and `--only` filtering."""
        return "-".join(str(value) if not isinstance(value, tuple) else "+".join(map(str, value)) for value in astuple(self))

    @property
    def interlaced(self) -> bool:
        """True when `format` carries interlaced fields rather than progressive frames."""
        return "i" in self.format

    @property
    def output_height(self) -> int:
        """Output raster height in pixels (720 when `output == "to720"`, else input height)."""
        return 720 if self.output == "to720" else int(self.format.split("i" if self.interlaced else "p")[0])

    @property
    def output_rate(self) -> Fraction:
        """Output frame/field rate in Hz (`NTSC` when `output == "to5994"`, else native rate)."""
        return NTSC if self.output == "to5994" else FORMATS[self.format]


# Option domain covered pairwise by `every_pair()`.
OPTIONS: Final[dict[str, tuple]] = {
    "picture": ("pattern", "bunny", "match"),
    "format": tuple(FORMATS),
    "channels": (8, 16),
    "order": ("straight", "shuffled"),
    "delays": ((0, 0), (0, 200), (300, 0), (1000, 1200)),
    "codecs": (("h264", "h264"), ("h265", "h264"), ("h264", "av1"), ("h265", "av1")),
    "bframes": (0, 2),
    "output": ("native", "to720", "to5994"),
    "buffer": ("off", "on"),
    "on_loss": ("slate", "freeze"),
}


def every_pair() -> list[Case]:
    """Greedy: each new case is the one that brings together most pairs not seen yet."""
    names = list(OPTIONS)
    pending = {((a, x), (b, y)) for a, b in itertools.combinations(names, 2) for x in OPTIONS[a] for y in OPTIONS[b]}
    cases = []
    while pending:
        chosen: dict[str, object] = dict(max(pending, key=repr))
        for name in names:
            if name in chosen:
                continue
            def gain(value: object, name: str = name) -> int:
                known = [(n, v) for n, v in chosen.items()]
                return sum(1 for item in known if tuple(sorted((item, (name, value)), key=lambda i: names.index(i[0]))) in pending)
            # Turns ties around, so no value is favored.
            rotated = OPTIONS[name][len(cases) % len(OPTIONS[name]):] + OPTIONS[name][:len(cases) % len(OPTIONS[name])]
            chosen[name] = max(rotated, key=gain)
        pending -= {((a, chosen[a]), (b, chosen[b])) for a, b in itertools.combinations(names, 2)}
        cases.append(Case(**{field.name: chosen[field.name] for field in fields(Case)}))
    return cases


def marker_frames(rate: Fraction, interlaced: bool) -> list[int]:
    """One flash per second. A flash that fills one field alone could be missed: it starts on a whole frame."""
    step = 2 if interlaced else 1
    return [math.ceil(second * rate / step) * step for second in range(1, FEED_SECONDS)]


def tones(channels: int, beeps_s: Sequence[float]) -> bytes:
    """One tone per channel, and in channel 1 a beep together with each flash."""
    time_s = np.arange(FEED_SECONDS * SAMPLE_RATE) / SAMPLE_RATE
    samples = np.stack([TONE_VOLUME_LINEAR * np.sin(2 * np.pi * hz * time_s) for hz in CHANNEL_FREQUENCIES_HZ[:channels]], 1)
    for beep in beeps_s:
        on = (time_s >= beep) & (time_s < beep + 0.04)
        samples[on, 0] += 0.1 * np.sin(2 * np.pi * 3000 * time_s[on])
    return samples.astype("<f4").tobytes()


def picture_input(picture: str, sources: Path | None) -> tuple[str, list[str]]:
    """Returns `(resolved_name, ffmpeg_input_args)`, falling back to `testsrc2` if footage is absent."""
    found = sorted(sources.glob(f"{picture}.*")) if sources else []
    if found:
        return picture, ["-ss", str(SOURCE_START_S[picture]), "-i", str(found[0])]
    return "pattern", ["-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=60000/1001"]


def picture_filter(picture: str, case: Case) -> str:
    """Builds the FFmpeg video filtergraph that formats, optionally deinterlaces/reinterlaces, and adds flashes."""
    rate = FORMATS[case.format]
    height = int(case.format.split("i" if case.interlaced else "p")[0])
    frames = marker_frames(rate, case.interlaced)
    if picture == "match" and case.format == "1080i5994":
        # The camera's own fields, untouched.
        flash = "+".join(f"eq(n,{frame // 2})" for frame in frames)
        return f"setfield=tff,drawbox=color=white:t=fill:enable='{flash}'"
    flash = "+".join(f"between(n,{frame},{frame + int(case.interlaced)})" for frame in frames)
    steps = ["bwdif=mode=send_field:parity=tff"] if picture == "match" else []
    steps += [f"fps={rate}", f"scale={height * 16 // 9}:{height}", "format=yuv420p", f"drawbox=color=white:t=fill:enable='{flash}'"]
    if case.interlaced:
        steps.append("interlace=scan=tff:lowpass=off")
    return ",".join(steps)


# Per-output-path locks so worker threads do not encode the same cached feed simultaneously.
FEED_LOCKS: Final[dict[Path, threading.Lock]] = {}
# Guards lookups/insertions into `FEED_LOCKS`.
FEED_LOCKS_GUARD: Final[threading.Lock] = threading.Lock()


def encode_feed(path: Path, video: list[str], graph: str, audio: bytes, channels: int, interlaced: bool, gop: int) -> None:
    """Encodes a cached 12 Mbps CBR-like H.264 + multi-track AAC MPEG-TS test feed atomically via `.partial`."""
    pairs = channels // 2
    split = ";".join(f"[1:a]pan=stereo|c0=c{2 * n}|c1=c{2 * n + 1}[a{n}]" for n in range(pairs))
    maps = [argument for n in range(pairs) for argument in ("-map", f"[a{n}]")]
    scan = ["-flags", "+ildct+ilme", "-x264-params", "tff=1"] if interlaced else []
    partial = path.with_suffix(".partial")
    # The samples come first in a file: two inputs through one pipe would block each other.
    raw = path.with_suffix(".f32")
    raw.write_bytes(audio)
    try:
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-y", *video, "-f", "f32le", "-ar", str(SAMPLE_RATE), "-ac", str(channels),
             "-i", str(raw), "-filter_complex", f"[0:v:0]{graph},setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709[v];{split}",
             "-map", "[v]", *maps, "-t", str(FEED_SECONDS), "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
             "-b:v", "12M", "-maxrate", "12M", "-bufsize", "12M", "-g", str(gop), *scan, "-c:a", "aac", "-b:a", "192k",
             "-f", "mpegts", str(partial)], check=True, timeout=300)
    finally:
        raw.unlink()
    partial.rename(path)


def feed(case: Case, sources: Path | None) -> Path:
    """Returns the cached MPEG-TS feed path for `case`, encoding it once under a per-path lock."""
    picture, video = picture_input(case.picture, sources)
    path = Path(os.environ.get("BME_E2E_OUT", "out/e2e")).resolve() / "feeds" / f"{picture}-{case.format}-{case.channels}ch.ts"
    with FEED_LOCKS_GUARD:
        lock = FEED_LOCKS.setdefault(path, threading.Lock())
    with lock:
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            rate = FORMATS[case.format]
            beeps = [float(frame / rate) for frame in marker_frames(rate, case.interlaced)]
            gop = round(rate / 2 if case.interlaced else rate)
            encode_feed(path, video, picture_filter(picture, case), tones(case.channels, beeps), case.channels, case.interlaced, gop)
    return path


def case_yaml(case: Case) -> str:
    """Builds a `config_version: 1` NVENC YAML config representing `case`."""
    rate, height = case.output_rate, case.output_height
    profiles = "".join(f"""
  {codec}: {{ codec: {codec}, encoder: nvenc, resolution: {height * 16 // 9}x{height}, fps: {rate.numerator}/{rate.denominator},
    interlaced: {"deinterlace" if case.interlaced else "preserve"}, rate_control: cbr, bitrate_kbps: 6000, vbv_buffer_ms: 1000,
    gop_frames: {round(rate)}, preset: p5, tune: hq, bframes: {case.bframes} }}""" for codec in dict.fromkeys(case.codecs))
    audio_map = "".join(f"\n    - {{ track: {n // 2}, channel: {n % 2}, to: {n + 1} }}" for n in range(case.channels))
    video_ms, audio_ms = case.delays
    return f"""
config_version: 1
program: {{ id: pgm1, name: Combinations }}
input:
  type: srt
  mode: listener
  port_env: IN_PORT
  passphrase_env: IN_PASS
  latency_ms: 200
  video: {{ format: {case.format}, field_order: tff, color: bt709-limited }}
  audio_map:{audio_map}
delays: {{ video_ms: {video_ms}, audio_ms: {audio_ms} }}
output_buffer: {{ enabled: {"true" if case.buffer == "on" else "false"} }}
contingency: {{ {"freeze: null, " if case.on_loss == "slate" else ""}failover_confirm_ms: 1000, recovery_confirm_ms: 500, recovery: automatic, audio: {"silence" if case.on_loss == "slate" else "preserve"} }}
video_profiles:{profiles}
destinations:
  - {{ id: srt, protocol: srt, url_env: SRT_URL, passphrase_env: SRT_PASS, video_profile: {case.codecs[0]},
      audio_format: aac-{case.channels // 2}x2 }}
  - id: rtmp
    protocol: {"rtmp" if case.codecs[1] == "h264" else "ertmp"}
    url_env: RTMP_URL
    key_env: RTMP_KEY
    video_profile: {case.codecs[1]}
    tracks:
      - {{ name: mix, codec: aac, bitrate_kbps: 192,
          L: [ {{ channel: 1, gain_db: 0 }}, {{ channel: 5, gain_db: -6 }} ], R: [ {{ channel: 2, gain_db: 0 }} ] }}
"""


def check_picture(report: Report, name: str, capture: Path, case: Case, codec: str) -> None:
    """Checks codec, pixel dimensions, and monotonic uninterrupted video/audio timelines.

    What it proves: output matches target codec and 16:9 raster, with no
    timestamp regressions or gaps beyond `period_ms + FLV_ROUNDING_MS` (allowing
    even silence-fill spacing during an opening audio delay).
    Units: pixels; ms. Blind spots: does not inspect decoded pixel quality,
    color range, scan-type flags, or A/V sync.
    """
    check_codec(report, name, capture, codec)
    shown = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0",
                            str(capture)], capture_output=True, text=True, check=True, timeout=60).stdout.split()[0].strip(",")
    report.check(f"{name}: raster", shown == f"{case.output_height * 16 // 9},{case.output_height}", shown)
    for selector, period_ms in (("v:0", 1000 / float(case.output_rate)), ("a:0", AAC_FRAME_MS)):
        # MediaMTX keeps only the PTS of H.265.
        is_dts_recomputed = name == "RTMP" and codec == "h265" and selector == "v:0"
        line = analyze_timeline(capture, selector, is_dts_recomputed)
        opening_ms = silence_step_ms(case.delays[1]) if selector == "a:0" else period_ms
        ok = line.non_monotonic_dts == 0 and has_steady_steps(line.timestamps, case.delays[1] / 1000, opening_ms, period_ms)
        report.check(f"{name}: uninterrupted {selector}", ok, f"{line.packets} units, max step {line.max_gap_ms:.2f} ms")


def silence_step_ms(delay_ms: float) -> float:
    """The engine opens a delayed sound with silence, spread evenly because a delay is rarely a whole number of frames."""
    hole_ms = delay_ms + AAC_FRAME_MS
    return hole_ms / round(hole_ms / AAC_FRAME_MS)


def has_steady_steps(timestamps: tuple[float, ...], opening_s: float, opening_ms: float, period_ms: float) -> bool:
    """Returns True if every consecutive delta stays within `opening_ms` (during opening) or `period_ms` + 1 ms."""
    opened = timestamps[0] + opening_s
    return all((b - a) * 1000 <= (max(opening_ms, period_ms) if a <= opened else period_ms) + FLV_ROUNDING_MS + 1e-6
               for a, b in zip(timestamps, timestamps[1:]))


def check_delay(report: Report, name: str, capture: Path, case: Case, marker_ms: float = 1000) -> None:
    """A picture can only move by whole frames, of the input and of the output.

    What it proves: measured audio-minus-video offset matches configured
    `audio_ms - video_ms` modulo `marker_ms` across at least three markers.
    Unit: ms. Tolerance: `< 1000 / min(output_rate, input_rate)` ms (one frame
    of the slower rate). Blind spots: wrapping modulo `marker_ms` hides errors
    equal to a whole number of marker periods; checks position 0 only.
    """
    video_ms, audio_ms = case.delays
    # The meter pairs each flash with the nearest beep, so a longer delay shows less whole periods.
    errors = (offset - (audio_ms - video_ms) for offset in measure_offsets(capture))
    offsets = [(error + marker_ms / 2) % marker_ms - marker_ms / 2 for error in errors]
    allowed = 1000 / float(min(case.output_rate, FORMATS[case.format]))
    worst = max((abs(offset) for offset in offsets), default=float("inf"))
    report.check(f"{name}: sound {audio_ms - video_ms:+d} ms from the picture", len(offsets) >= 3 and worst < allowed,
                 f"{len(offsets)} markers, error {min(offsets, default=0):+.1f}..{max(offsets, default=0):+.1f} ms")


def live_window(capture: Path) -> tuple[float, float]:
    """The longest live stretch: real footage may have dark frames."""
    luma = _luma(capture)
    start, end = max(_live_spans(luma, BLACK_LUMA), key=lambda span: span[1] - span[0])
    return start - luma[0][0], end - luma[0][0]


def run_case(rig: Rig, report: Report, case: Case, sources: Path | None) -> None:
    """Runs one pairwise `Case` end to end, optionally shuffling audio on air, and checks both outputs."""
    rig.config.write_text(case_yaml(case))
    capture = on_air(rig)
    rig.start_sender(FEED_SECONDS + 5, feed(case, sources))
    rig.wait_live()
    # A delay holds back the sound and the picture; the first window needs 6 s of both.
    time.sleep(7.5 + max(case.delays) / 1000)
    order, stereo = tuple(range(1, case.channels + 1)), None
    if case.order == "shuffled":
        order, stereo = SHUFFLED[case.channels], SHUFFLED_STEREO
        rig.command("set_audio_mapping", update={"destinations": [position_mapping("srt", order), position_mapping("rtmp", stereo)]})
    rig.wait_exit("sender", 30)
    status = rig.status()
    dropped = status["liveness"]["ingest_frames_dropped_total"]
    report.check("engine: no input frame dropped", dropped == 0, dropped)
    report.check(f"engine: output buffer {case.buffer}, nothing left late", status["output_buffer"]["late_units_total"] == 0,
                 status["output_buffer"])
    finish(report, rig)
    transport = analyze_transport(capture)
    report.check("SRT: continuity counters", transport.continuity_errors == 0, f"{transport.continuity_errors} errors")
    recordings = rig.rtmp_recordings()
    report.check("RTMP: one unbroken session", len(recordings) == 1, f"{len(recordings)} recordings")
    outputs = (("SRT", capture, "ts", case.codecs[0], expected_positions(order)),
               ("RTMP", recordings[0], rig.recording, case.codecs[1], expected_positions(stereo) if stereo else expected_mix()))
    for name, received, suffix, codec, expected in outputs:
        check_picture(report, name, received, case, codec)
        start, end = live_window(received)
        check_delay(report, name, cut(received, start + SETTLE_S, 5, f"{name}-sync.{suffix}"), case)
        check_channels(report, name, cut(received, end - 4.5, 3, f"{name}-tail.{suffix}"), expected)


def decode_channels(media: Path, streams: int, start_s: float, seconds: float) -> np.ndarray:
    """All stereo tracks side by side, one column per channel."""
    tracks = []
    for index in range(streams):
        raw = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-ss", str(start_s), "-i", str(media), "-t", str(seconds), "-map", f"0:a:{index}",
                              "-ac", "2", "-ar", str(SAMPLE_RATE), "-f", "f32le", "-"], capture_output=True, check=True, timeout=60).stdout
        tracks.append(np.frombuffer(raw, "<f4").reshape(-1, 2))
    shortest = min(len(track) for track in tracks)
    return np.concatenate([track[:shortest] for track in tracks], 1)


def likeness(heard: np.ndarray, sent: np.ndarray) -> float:
    """Highest normalized correlation at any time shift; 1 is the same sound."""
    heard, sent = heard - heard.mean(), sent - sent.mean()
    size = 1 << (len(heard) + len(sent)).bit_length()
    match = np.fft.irfft(np.conj(np.fft.rfft(heard, size)) * np.fft.rfft(sent, size), size)
    energy = np.concatenate(([0.0], np.cumsum(sent.astype(np.float64) ** 2)))
    shifts = np.arange(len(sent) - len(heard))
    window = np.sqrt(np.maximum(energy[shifts + len(heard)] - energy[shifts], 1e-12))
    return float(np.max(np.abs(match[shifts]) / window) / max(np.linalg.norm(heard), 1e-12))


def microphones(rig: Rig, report: Report, source: Path) -> None:
    """Eight real microphones hear almost the same crowd, and must still leave each in its place."""
    case = Case("match", "1080i5994", 8, "shuffled", (0, 0), ("h264", "h264"), 2, "native")
    path = Path(os.environ.get("BME_E2E_OUT", "out/e2e")).resolve() / "feeds" / "match-microphones.ts"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        audio = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-i", str(source), "-map", "0:a:0", "-t", str(FEED_SECONDS), "-f", "f32le",
                                "-ar", str(SAMPLE_RATE), "-"], capture_output=True, check=True, timeout=120).stdout
        encode_feed(path, ["-i", str(source)], "setfield=tff", audio, 8, True, 30)
    rig.config.write_text(case_yaml(case))
    capture = on_air(rig)
    rig.start_sender(FEED_SECONDS + 5, path)
    rig.wait_live()
    time.sleep(1)
    order = SHUFFLED[8]
    rig.command("set_audio_mapping", update={"destinations": [position_mapping("srt", order)]})
    rig.wait_exit("sender", 30)
    finish(report, rig)
    _, end = live_window(capture)
    heard = decode_channels(capture, 4, end - 6, 4)
    sent = decode_channels(path, 4, 0, FEED_SECONDS)
    for position, channel in enumerate(order):
        scores = [likeness(heard[:, position], sent[:, n]) for n in range(8)]
        best = int(np.argmax(scores)) + 1
        second = sorted(scores)[-2]
        report.check(f"SRT position {position + 1}: microphone {channel}", best == channel and scores[best - 1] > 0.9,
                     f"heard {best}, likeness {scores[best - 1]:.3f}, next best {second:.3f}")


def attempt(index: int, name: str, scenario: functools.partial, options: dict[str, object]) -> tuple[str, Report]:
    """Runs one job inside a dedicated `Rig` and records unexpected exceptions as failures."""
    report = Report()
    try:
        with Rig(name, BASE_PORT + 10 * index, "nvenc", **options) as rig:
            scenario(rig, report)
    except (CheckFailed, OSError, subprocess.SubprocessError, KeyError, IndexError, TypeError, ValueError):
        report.check("completed", False, traceback.format_exc(limit=4))
    return name, report


def summarize(cases: Sequence[Case], results: dict[str, Report]) -> None:
    """Failures per value: a value that always fails is the cause; one that sometimes does needs its pair."""
    for option in OPTIONS:
        counts = []
        for value in OPTIONS[option]:
            reports = [results[case.name] for case in cases if getattr(case, option) == value]
            shown = "+".join(map(str, value)) if isinstance(value, tuple) else value
            counts.append(f"{shown} {sum(report.failed for report in reports)}/{len(reports)}")
        print(f"  failed by {option}: {', '.join(counts)}")


def main() -> int:
    """CLI entry point: lists or runs pairwise NVENC combinations and prints per-value failure tallies."""
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--jobs", type=int, default=4, help="cases at once; each may use two of the GPU's encoding sessions")
    parser.add_argument("--sources", type=Path)
    parser.add_argument("--only", default="", help="cases whose name contains this")
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    cases = [case for case in every_pair() if args.only in case.name]
    if args.list:
        print("\n".join(case.name for case in cases), f"\n{len(cases)} of {math.prod(len(v) for v in OPTIONS.values())} combinations")
        return 0
    jobs = [(case.name, functools.partial(run_case, case=case, sources=args.sources), {"rtmp_codec": case.codecs[1]}) for case in cases]
    match = sorted(args.sources.glob("match.*")) if args.sources else []
    if match and args.only in "microphones":
        jobs.append(("microphones", functools.partial(microphones, source=match[0]), {}))
    # Before any engine starts: encoding competes with it for the CPU.
    with ThreadPoolExecutor(3) as pool:
        list(pool.map(lambda case: feed(case, args.sources), cases))
    started = time.monotonic()
    with ThreadPoolExecutor(args.jobs) as pool:
        futures = [pool.submit(attempt, index, *job) for index, job in enumerate(jobs)]
        results = dict(future.result() for future in futures)
    for name, report in results.items():
        print(f"{'FAIL' if report.failed else 'PASS'} {name}")
        print("\n".join(report.lines), flush=True)
    summarize(cases, results)
    failed = sum(report.failed for report in results.values())
    print(json.dumps({"cases": len(results), "failed": failed, "seconds": round(time.monotonic() - started)}))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
