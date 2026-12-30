#!/usr/bin/env python3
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

FFMPEG_TIMEOUT_SECONDS: Final[float] = 180.0
FFPROBE_TIMEOUT_SECONDS: Final[float] = 30.0
VIDEO_WIDTH: Final[int] = 64
VIDEO_HEIGHT: Final[int] = 36
MIN_FLASH_LUMA: Final[float] = 220.0
BEEP_FREQUENCY_HZ: Final[float] = 3_000.0
SAMPLE_RATE: Final[int] = 48_000
BEEP_WINDOW_MS: Final[float] = 1.0
# Markers are 1 s apart: a flash and a beep further apart than half of that are not the same marker.
MAX_PAIR_DISTANCE_S: Final[float] = 0.5
MIN_BEEP_AMPLITUDE: Final[float] = 0.04
PTS_RE: Final[re.Pattern[str]] = re.compile(
    r"\bn:\s*(\d+).*?\bpts_time:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)"
)


class MediaError(Exception):
    pass


@dataclass(frozen=True)
class SyncPair:
    flash_seconds: float
    beep_seconds: float

    @property
    def offset_ms(self) -> float:
        return (self.beep_seconds - self.flash_seconds) * 1_000.0


@dataclass(frozen=True)
class SyncResult:
    pairs: tuple[SyncPair, ...]
    unmatched_flashes: tuple[float, ...]
    unmatched_beeps: tuple[float, ...]
    frame_period_ms: float
    field_order: str

    @property
    def offsets_ms(self) -> tuple[float, ...]:
        return tuple(pair.offset_ms for pair in self.pairs)

    @property
    def ok(self) -> bool:
        return (
            bool(self.pairs)
            and not self.unmatched_flashes
            and not self.unmatched_beeps
            and all(abs(offset) < self.frame_period_ms for offset in self.offsets_ms)
        )


@dataclass(frozen=True)
class DecodedVideo:
    mean_luma: NDArray[np.float64]
    pts_seconds: tuple[float, ...]


@dataclass(frozen=True)
class DecodedAudio:
    samples: NDArray[np.float32]
    initial_pts_seconds: float


@dataclass(frozen=True)
class VideoMetadata:
    r_frame_rate: str
    field_order: str


def group_indices(
    indices: Sequence[int],
    max_gap: int = 1,
) -> tuple[tuple[int, ...], ...]:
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
    text = stderr.decode("utf-8", errors="replace")
    by_index = {int(index): float(pts) for index, pts in PTS_RE.findall(text)}
    if not by_index:
        raise MediaError(f"{operation}: showinfo produced no PTS")
    return tuple(by_index[index] for index in sorted(by_index))


INTERLACED_ORDERS: Final[frozenset[str]] = frozenset({"tt", "bb", "tb", "bt"})


def decode_video(path: Path, separate_fields: bool = False) -> DecodedVideo:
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
    if not isinstance(value, dict):
        raise MediaError(f"{context}: expected JSON object")
    return cast(Mapping[str, object], value)


def probe_video(path: Path) -> VideoMetadata:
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
    parser = argparse.ArgumentParser(description="Measure A/V sync marker offset")
    parser.add_argument("media_file", type=Path)
    parser.add_argument("--json", type=Path, dest="json_output")
    parser.add_argument("--position", type=int, default=0,
                        help="output position that carries the beep, two positions per track")
    return parser


def run_measurement(path: Path, position: int = 0) -> SyncResult:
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
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"{json.dumps(report, ensure_ascii=False, indent=2)}\n",
            encoding="utf-8",
        )
    except OSError as error:
        raise MediaError(f"write report {path}: {error}") from error


def main() -> int:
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
