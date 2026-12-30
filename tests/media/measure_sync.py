#!/usr/bin/env python3
"""Measure A/V sync offset between flash and beep markers in a media file.

Decodes video luma and one audio channel in separate FFmpeg passes using original
timestamps (`-copyts`), detects white flashes and 3 kHz beep onsets (1 ms resolution),
and pairs them. Passes when every marker matches and `|audio - video| < 1 frame`.
"""
from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from typing import Final, cast

import numpy as np
from numpy.typing import NDArray

# Subprocess timeouts (s) for decoding and probing media files.
FFMPEG_TIMEOUT_SECONDS: Final[float] = 180.0
FFPROBE_TIMEOUT_SECONDS: Final[float] = 30.0
# Downscaled grayscale raster (pixels) used to compute mean frame luma quickly.
VIDEO_WIDTH: Final[int] = 64
VIDEO_HEIGHT: Final[int] = 36
# Minimum mean 8-bit luma (0..255) for a frame or field to count as a white flash.
MIN_FLASH_LUMA: Final[float] = 220.0
# Expected sync marker beep frequency (Hz) emitted by sender.py.
BEEP_FREQUENCY_HZ: Final[float] = 3_000.0
# Audio sample rate requested from FFmpeg (Hz) for beep detection.
SAMPLE_RATE: Final[int] = 48_000
# Detection window length (ms); sets time resolution to 1 ms (48 samples at 48 kHz).
BEEP_WINDOW_MS: Final[float] = 1.0
# Markers are 1 s apart: a flash and a beep further apart than half of that are not the same marker.
MAX_PAIR_DISTANCE_S: Final[float] = 0.5
# Minimum linear single-bin DFT amplitude to detect a beep (nominal sender beep amplitude is 0.1).
MIN_BEEP_AMPLITUDE: Final[float] = 0.04
# Extracts frame/block index `n` and `pts_time` (s) from FFmpeg showinfo/ashowinfo stderr.
PTS_RE: Final[re.Pattern[str]] = re.compile(
    r"\bn:\s*(\d+).*?\bpts_time:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)"
)


class MediaError(Exception):
    """Raised when probing, decoding, parsing, or writing reports fails."""
    pass


@dataclass(frozen=True)
class SyncPair:
    """One matched flash and beep marker pair, with timestamps in seconds."""
    flash_seconds: float
    beep_seconds: float

    @property
    def offset_ms(self) -> float:
        """Audio minus video offset (ms); positive means audio arrives late."""
        return (self.beep_seconds - self.flash_seconds) * 1_000.0


@dataclass(frozen=True)
class SyncResult:
    """Complete A/V sync measurement result for one media file and audio position.

    `frame_period_ms` is the full frame duration (ms; 2× field period for interlaced video).
    `field_order` is the ffprobe value (e.g. `progressive`, `tt`, `tb`, `bb`, `bt`, `unknown`).
    """
    pairs: tuple[SyncPair, ...]
    unmatched_flashes: tuple[float, ...]
    unmatched_beeps: tuple[float, ...]
    frame_period_ms: float
    field_order: str

    @property
    def offsets_ms(self) -> tuple[float, ...]:
        """Signed `audio - video` offset (ms) for each matched pair."""
        return tuple(pair.offset_ms for pair in self.pairs)

    @property
    def ok(self) -> bool:
        """True if at least one pair exists, none are unmatched, and all |offset| < 1 frame."""
        return (
            bool(self.pairs)
            and not self.unmatched_flashes
            and not self.unmatched_beeps
            and all(abs(offset) < self.frame_period_ms for offset in self.offsets_ms)
        )


@dataclass(frozen=True)
class DecodedVideo:
    """Mean grayscale luma (0..255) and PTS (s) for each decoded frame or field."""
    mean_luma: NDArray[np.float64]
    pts_seconds: tuple[float, ...]


@dataclass(frozen=True)
class DecodedAudio:
    """Mono float32 PCM samples at SAMPLE_RATE and the first packet's PTS (s)."""
    samples: NDArray[np.float32]
    initial_pts_seconds: float


@dataclass(frozen=True)
class VideoMetadata:
    """Stream timing metadata reported by ffprobe (`r_frame_rate` fraction and `field_order`)."""
    r_frame_rate: str
    field_order: str


def group_indices(
    indices: Sequence[int],
    max_gap: int = 1,
) -> tuple[tuple[int, ...], ...]:
    """Group sorted integer indices where consecutive members differ by at most `max_gap`."""
    if not indices:
        return ()
    groups: list[list[int]] = [[indices[0]]]
    for index in indices[1:]:
        if index - groups[-1][-1] <= max_gap:
            groups[-1].append(index)
        else:
            groups.append([index])
    return tuple(tuple(group) for group in groups)


def detect_flashes(
    mean_luma: Sequence[float],
    pts_seconds: Sequence[float],
    threshold: float = MIN_FLASH_LUMA,
) -> tuple[float, ...]:
    """Return onset PTS (s) for each contiguous run of frames/fields at or above `threshold`.

    Proves: when each white flash marker starts in decoded video.
    Unit: seconds (s). Time resolution is one frame period (progressive) or one field period
    (interlaced with `separate_fields=True`). Detection threshold is mean 8-bit luma >= `threshold` (default 220.0).
    Blind spots: ignores a flash already active at index 0, and cannot see flashes dimmer
    than `threshold` (e.g., heavily compressed or overlaid video).
    """
    if len(mean_luma) != len(pts_seconds):
        raise ValueError("luma and PTS sequences must have the same length")
    indices = [index for index, mean in enumerate(mean_luma) if mean >= threshold]
    # A flash already on in the first picture began before it, nobody knows when.
    return tuple(pts_seconds[group[0]] for group in group_indices(indices) if group[0] > 0)


def goertzel_amplitudes(
    samples: NDArray[np.float32],
    sample_rate: int = SAMPLE_RATE,
    frequency_hz: float = BEEP_FREQUENCY_HZ,
    window_ms: float = BEEP_WINDOW_MS,
) -> NDArray[np.float64]:
    """Compute per-window linear tone amplitude at `frequency_hz` using a Hann-windowed single-bin DFT.

    Despite the function name, computes a direct complex-exponential dot product rather than
    the Goertzel IIR recurrence. Removes each window's DC offset and returns an empty array if
    fewer than one full window is present. Window step equals `round(sample_rate * window_ms / 1000)` samples.
    """
    size = round(sample_rate * window_ms / 1_000.0)
    count = samples.size // size
    if count == 0:
        return np.empty(0, dtype=np.float64)
    windows = samples[: count * size].reshape(count, size).astype(np.float64)
    windows -= windows.mean(axis=1, keepdims=True)
    window = np.hanning(size)
    indices = np.arange(size, dtype=np.float64)
    kernel = np.exp(-2j * math.pi * frequency_hz * indices / sample_rate)
    return 2.0 * np.abs((windows * window) @ kernel) / window.sum()


def detect_beep_onsets(
    samples: NDArray[np.float32],
    initial_pts_seconds: float,
    sample_rate: int = SAMPLE_RATE,
) -> tuple[float, ...]:
    """Return onset PTS (s) for each 3 kHz beep burst in mono PCM samples.

    Proves: when each sync beep begins relative to `initial_pts_seconds`.
    Unit: seconds (s) at 1 ms window resolution (BEEP_WINDOW_MS).
    Tolerance: amplitude >= max(MIN_BEEP_AMPLITUDE, 4 * median floor); `max_gap=2` bridges at most
    one missing 1 ms window (a 1 ms gap), and `len(group) >= 5` requires at least 5 active
    1 ms windows (not necessarily contiguous). Ignores bursts already active at window 0.
    Blind spots: assumes decoded PCM samples are strictly contiguous from `initial_pts_seconds`
    (cannot detect mid-stream audio drops unless FFmpeg inserts silence).
    """
    amplitudes = goertzel_amplitudes(samples, sample_rate)
    if amplitudes.size == 0:
        return ()
    floor = float(np.median(amplitudes))
    threshold = max(MIN_BEEP_AMPLITUDE, floor * 4.0)
    active = np.flatnonzero(amplitudes >= threshold).tolist()
    groups = (group for group in group_indices(active, max_gap=2) if len(group) >= 5 and group[0] > 0)
    window_seconds = BEEP_WINDOW_MS / 1_000.0
    return tuple(initial_pts_seconds + group[0] * window_seconds for group in groups)


def pair_events(
    flashes_seconds: Sequence[float],
    beeps_seconds: Sequence[float],
    frame_period_ms: float,
    field_order: str = "progressive",
) -> SyncResult:
    """Greedily match each flash to the nearest unused beep within MAX_PAIR_DISTANCE_S (0.5 s).

    Returns a SyncResult whose `ok` property checks `abs(offset_ms) < frame_period_ms`
    and zero unmatched markers. Blind spot: if an entire marker (both flash and beep) is
    missing from the middle of a stream, pairing still passes.
    """
    available = set(range(len(beeps_seconds)))
    pairs: list[SyncPair] = []
    unmatched_flashes: list[float] = []
    for flash in flashes_seconds:
        index = min(available, key=lambda item: abs(beeps_seconds[item] - flash), default=None)
        if index is None or abs(beeps_seconds[index] - flash) > MAX_PAIR_DISTANCE_S:
            unmatched_flashes.append(flash)
            continue
        available.remove(index)
        pairs.append(SyncPair(flash, beeps_seconds[index]))
    return SyncResult(
        tuple(pairs),
        tuple(unmatched_flashes),
        tuple(beeps_seconds[index] for index in sorted(available)),
        frame_period_ms,
        field_order,
    )


def run_command(
    command: Sequence[str],
    timeout: float,
    operation: str,
) -> subprocess.CompletedProcess[bytes]:
    """Run an external tool with timeout, raising MediaError on missing binary, timeout, or non-zero exit."""
    try:
        process = subprocess.run(
            command,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as error:
        raise MediaError(f"{operation}: executable not found: {command[0]}") from error
    except subprocess.TimeoutExpired as error:
        raise MediaError(f"{operation}: timeout after {timeout:.0f}s") from error
    if process.returncode != 0:
        detail = process.stderr.decode("utf-8", errors="replace").strip()
        raise MediaError(f"{operation}: {detail or f'exit code {process.returncode}'}")
    return process


def extract_pts(stderr: bytes, operation: str) -> tuple[float, ...]:
    """Parse ordered PTS values (s) from FFmpeg showinfo/ashowinfo stderr output.

    Raises MediaError if no timestamps are found.
    """
    text = stderr.decode("utf-8", errors="replace")
    by_index = {int(index): float(pts) for index, pts in PTS_RE.findall(text)}
    if not by_index:
        raise MediaError(f"{operation}: showinfo produced no PTS")
    return tuple(by_index[index] for index in sorted(by_index))


# ffprobe `field_order` values indicating interlaced video (top/bottom field orders).
INTERLACED_ORDERS: Final[frozenset[str]] = frozenset({"tt", "bb", "tb", "bt"})


def decode_video(path: Path, separate_fields: bool = False) -> DecodedVideo:
    """Decode `0:v:0` to 64x36 grayscale frames (or fields) preserving original timestamps.

    Raises MediaError on FFmpeg failure, incomplete output, or >2-frame PTS mismatch.
    """
    command = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "info",
        # Video and audio are decoded by separate processes: without the original
        # timestamps, each one is rebased to its own stream start and any difference
        # in stream start times would be misreported as an A/V offset.
        "-copyts",
        "-i",
        str(path),
        "-map",
        "0:v:0",
        "-vf",
        # For interlaced video, measure per field: locates the flash to 1-field
        # resolution regardless of the source field/frame phase.
        ("separatefields," if separate_fields else "")
        + f"scale={VIDEO_WIDTH}:{VIDEO_HEIGHT},format=gray,showinfo",
        # The default frame sync duplicates frames after showinfo has logged them,
        # shifting every later frame against its timestamp by one field or frame.
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "gray",
        "-",
    ]
    process = run_command(command, FFMPEG_TIMEOUT_SECONDS, "decode video")
    frame_size = VIDEO_WIDTH * VIDEO_HEIGHT
    if not process.stdout or len(process.stdout) % frame_size != 0:
        raise MediaError("decode video: empty output or incomplete frame")
    frames = np.frombuffer(process.stdout, dtype=np.uint8).reshape(-1, frame_size)
    pts = extract_pts(process.stderr, "decode video")
    # showinfo may omit the final flushed frame; up to 2 frames of trailing mismatch
    # are truncated, while more indicates inconsistent decoding.
    if abs(frames.shape[0] - len(pts)) > 2:
        raise MediaError(
            f"decode video: {frames.shape[0]} frames for {len(pts)} timestamps"
        )
    count = min(frames.shape[0], len(pts))
    frames, pts = frames[:count], pts[:count]
    return DecodedVideo(frames.mean(axis=1), pts)


def decode_audio(path: Path, position: int = 0) -> DecodedAudio:
    """Decode one mono channel identified by 0-based output `position` (2 channels per track).

    Preserves original timestamps (`-copyts`) and records only the first decoded block's PTS (s).
    Raises MediaError on FFmpeg failure, incomplete PCM output, or missing timestamps.
    """
    command = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "info",
        "-copyts",
        "-i",
        str(path),
        "-map",
        f"0:a:{position // 2}",
        "-af",
        f"pan=mono|c0=c{position % 2},ashowinfo",
        "-ar",
        str(SAMPLE_RATE),
        "-ac",
        "1",
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-",
    ]
    process = run_command(command, FFMPEG_TIMEOUT_SECONDS, "decode audio")
    if not process.stdout or len(process.stdout) % np.dtype("<f4").itemsize != 0:
        raise MediaError("decode audio: empty or incomplete PCM output")
    pts = extract_pts(process.stderr, "decode audio")
    samples = np.frombuffer(process.stdout, dtype="<f4")
    return DecodedAudio(samples, pts[0])


def require_object(value: object, context: str) -> Mapping[str, object]:
    """Assert that a parsed JSON value is a dict, or raise MediaError."""
    if not isinstance(value, dict):
        raise MediaError(f"{context}: expected JSON object")
    return cast(Mapping[str, object], value)


def probe_video(path: Path) -> VideoMetadata:
    """Read `r_frame_rate` and `field_order` for `v:0` using ffprobe.

    Defaults `field_order` to `"unknown"` when omitted; `"unknown"` is not in
    INTERLACED_ORDERS, so callers treat it as progressive (no field separation).
    """
    command = [
        "ffprobe",
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=r_frame_rate,field_order",
        "-of",
        "json",
        str(path),
    ]
    process = run_command(command, FFPROBE_TIMEOUT_SECONDS, "probe video")
    try:
        value: object = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise MediaError(f"probe video: invalid JSON: {error}") from error
    root = require_object(value, "ffprobe")
    streams = root.get("streams")
    if not isinstance(streams, list) or not streams:
        raise MediaError("probe video: missing video stream")
    stream = require_object(streams[0], "ffprobe.streams[0]")
    rate = stream.get("r_frame_rate")
    field_order = stream.get("field_order", "unknown")
    if not isinstance(rate, str) or not isinstance(field_order, str):
        raise MediaError("probe video: invalid r_frame_rate/field_order")
    return VideoMetadata(rate, field_order)


def calculate_frame_period_ms(
    pts_seconds: Sequence[float],
    r_frame_rate: str,
) -> float:
    """Estimate frame (or field, if separated) period (ms) from median positive PTS step.

    Falls back to `1000 / r_frame_rate` when fewer than two distinct PTS values exist.
    """
    diffs = np.diff(np.asarray(pts_seconds, dtype=np.float64))
    positive = diffs[diffs > 0]
    if positive.size:
        return float(np.median(positive) * 1_000.0)
    try:
        rate = Fraction(r_frame_rate)
    except (ValueError, ZeroDivisionError) as error:
        raise MediaError(f"invalid frame rate: {r_frame_rate}") from error
    if rate <= 0:
        raise MediaError(f"invalid frame rate: {r_frame_rate}")
    return float(1_000 / rate)


def create_report(result: SyncResult) -> dict[str, object]:
    """Serialize a SyncResult into the JSON report schema written by `--json`."""
    offsets = result.offsets_ms
    stats: dict[str, float] | None = None
    if offsets:
        stats = {
            "min_ms": min(offsets),
            "avg_ms": sum(offsets) / len(offsets),
            "max_ms": max(offsets),
        }
    return {
        "ok": result.ok,
        "criterion": "abs(offset) < 1 frame",
        "frame_period_ms": result.frame_period_ms,
        "field_order": result.field_order,
        "pairs": [
            {
                "flash_s": pair.flash_seconds,
                "beep_s": pair.beep_seconds,
                "offset_ms": pair.offset_ms,
                "offset_frames": pair.offset_ms / result.frame_period_ms,
            }
            for pair in result.pairs
        ],
        "stats": stats,
        "unmatched_flashes_s": list(result.unmatched_flashes),
        "unmatched_beeps_s": list(result.unmatched_beeps),
    }


def format_result(result: SyncResult) -> str:
    """Format a human-readable summary of a SyncResult for stdout."""
    offsets = result.offsets_ms
    lines = [
        f"A/V Sync: {'OK' if result.ok else 'FAIL'}",
        f"Frame period: {result.frame_period_ms:.3f} ms ({result.field_order})",
        f"Pairs found: {len(result.pairs)}",
    ]
    if offsets:
        avg = sum(offsets) / len(offsets)
        lines.append(
            f"Audio-video offset: min={min(offsets):+.3f} ms "
            f"avg={avg:+.3f} ms max={max(offsets):+.3f} ms"
        )
        lines.append(
            "Offsets in frames: "
            + ", ".join(f"{offset / result.frame_period_ms:+.3f}" for offset in offsets)
        )
    if result.unmatched_flashes:
        lines.append(f"Unmatched flashes: {len(result.unmatched_flashes)}")
    if result.unmatched_beeps:
        lines.append(f"Unmatched beeps: {len(result.unmatched_beeps)}")
    return "\n".join(lines)


def create_parser() -> argparse.ArgumentParser:
    """Build the command-line argument parser for measure_sync.py."""
    parser = argparse.ArgumentParser(description="Measure A/V sync marker offset")
    parser.add_argument("media_file", type=Path)
    parser.add_argument("--json", type=Path, dest="json_output")
    parser.add_argument("--position", type=int, default=0,
                        help="output position that carries the beep, two positions per track")
    return parser


def run_measurement(path: Path, position: int = 0) -> SyncResult:
    """Probe, decode video and audio, and measure A/V sync offset at output `position`.

    Proves: decoded audio-to-video offset on `0:v:0` and `0:a:{position // 2}` channel `position % 2`.
    Unit: milliseconds (ms) and frames (`offset_ms / frame_period_ms`).
    Tolerance: `abs(offset_ms) < 1 frame` (2 field periods when interlaced).
    Blind spots: only checks one audio position per call, assumes contiguous decoded PCM
    after `pts[0]`, and skips field separation if ffprobe mislabels interlaced video as
    progressive/unknown.
    """
    metadata = probe_video(path)
    interlaced = metadata.field_order in INTERLACED_ORDERS
    video = decode_video(path, separate_fields=interlaced)
    audio = decode_audio(path, position)
    flashes = detect_flashes(video.mean_luma, video.pts_seconds)
    beeps = detect_beep_onsets(audio.samples, audio.initial_pts_seconds)
    period = calculate_frame_period_ms(video.pts_seconds, metadata.r_frame_rate)
    if interlaced:
        period *= 2  # measured PTS are per field; the acceptance criterion remains 1 frame
    return pair_events(flashes, beeps, period, metadata.field_order)


def write_json(path: Path, report: Mapping[str, object]) -> None:
    """Write a JSON report to `path`, creating parent directories as needed."""
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"{json.dumps(report, ensure_ascii=False, indent=2)}\n",
            encoding="utf-8",
        )
    except OSError as error:
        raise MediaError(f"write report {path}: {error}") from error


def main() -> int:
    """CLI entry point; returns 0 if sync is OK, 1 on sync failure, 2 on media/IO error."""
    args = create_parser().parse_args()
    try:
        result = run_measurement(args.media_file, args.position)
        print(format_result(result))
        if args.json_output is not None:
            write_json(args.json_output, create_report(result))
        return 0 if result.ok else 1
    except (MediaError, OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
