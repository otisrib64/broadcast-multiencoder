#!/usr/bin/env python3
"""Verify true H.264 video cadence: VUI timing and PTS jitter.

ffprobe's r_frame_rate is a heuristic that flips to 60/1 on 1 tick of 90 kHz jitter;
receivers rely on VUI timing and timestamps, which is what this script verifies.
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from typing import Final

TICKS_90KHZ: Final[int] = 90_000
# 1 ms (90 ticks): at the start of a live SRT input, tsdemux corrects clock skew
# and shortens a few frames by up to ~0.3 ms (measured Oct 29). This stays well
# below 1 frame; re-timing output to exact cadence is a production engine item.
TOLERANCE_TICKS: Final[float] = 90.0
TIMEOUT_SECONDS: Final[int] = 120
# MPEG-TS PTS is 33 bits and wraps around; x264enc's 1000 h offset triggers wrap-around.
PTS_CYCLE: Final[int] = 2**33
VUI_PATTERN: Final[re.Pattern[str]] = re.compile(r"\b(num_units_in_tick|time_scale)\b.*=\s*(\d+)")


class MediaError(RuntimeError):
    pass


@dataclass(frozen=True)
class Cadence:
    vui_rate: Fraction
    max_deviation_ticks: float

    def ok(self, expected_rate: Fraction, tolerance_ticks: float = TOLERANCE_TICKS) -> bool:
        return self.vui_rate == expected_rate and self.max_deviation_ticks <= tolerance_ticks


def rate_from_vui(num_units_in_tick: int, time_scale: int) -> Fraction:
    # H.264: each frame spans 2 ticks (one per field), even for progressive video.
    return Fraction(time_scale, 2 * num_units_in_tick)


def unwrap_pts(pts: list[int]) -> list[int]:
    """Convert 33-bit PTS values (in file order) into a continuous monotonic sequence."""
    if not pts:
        return []
    continuous = [pts[0]]
    for previous, current in zip(pts, pts[1:]):
        delta = (current - previous) % PTS_CYCLE
        if delta >= PTS_CYCLE // 2:
            delta -= PTS_CYCLE
        continuous.append(continuous[-1] + delta)
    return continuous


def max_deviation_ticks(pts: list[int], rate: Fraction) -> float:
    period = TICKS_90KHZ / rate
    ordered = sorted(unwrap_pts(pts))
    deltas = (b - a for a, b in zip(ordered, ordered[1:]))
    return max((abs(float(delta - period)) for delta in deltas), default=0.0)


def run_command(command: list[str], operation: str) -> str:
    try:
        process = subprocess.run(command, capture_output=True, text=True, timeout=TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise MediaError(f"{operation}: {error}") from error
    if process.returncode != 0:
        raise MediaError(f"{operation}: {process.stderr.strip()[-300:]}")
    return process.stdout + process.stderr


def read_vui(path: Path) -> Fraction:
    output = run_command(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "debug",
            "-i",
            str(path),
            "-map",
            "0:v:0",
            "-c",
            "copy",
            "-bsf:v",
            "trace_headers",
            "-frames:v",
            "1",
            "-f",
            "null",
            "-",
        ],
        "read VUI",
    )
    fields = {name: int(value) for name, value in VUI_PATTERN.findall(output)}
    if {"num_units_in_tick", "time_scale"} - fields.keys():
        raise MediaError("read VUI: missing timing info in SPS")
    return rate_from_vui(fields["num_units_in_tick"], fields["time_scale"])


def read_pts(path: Path) -> list[int]:
    output = run_command(
        [
            "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts",
            "-of",
            "csv=p=0",
            str(path),
        ],
        "read PTS",
    )
    values = (line.strip().rstrip(",") for line in output.splitlines())
    pts = [int(value) for value in values if value.lstrip("-").isdigit()]
    if len(pts) < 2:
        raise MediaError("read PTS: fewer than 2 video packets with PTS")
    return pts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    parser.add_argument("expected_rate", type=Fraction, help="e.g., 60000/1001")
    parser.add_argument(
        "--tolerance-ms",
        type=float,
        default=TOLERANCE_TICKS * 1000 / TICKS_90KHZ,
        help="maximum PTS deviation; use 2 ms for RTMP destinations (FLV uses integer ms timestamps)",
    )
    args = parser.parse_args()
    try:
        rate = read_vui(args.file)
        cadence = Cadence(rate, max_deviation_ticks(read_pts(args.file), rate))
    except MediaError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    tolerance_ticks = args.tolerance_ms * TICKS_90KHZ / 1000
    verdict = "OK" if cadence.ok(args.expected_rate, tolerance_ticks) else "FAIL"
    print(
        f"Cadence: {verdict} (VUI {cadence.vui_rate}, max PTS deviation "
        f"{cadence.max_deviation_ticks:.1f} 90 kHz tick(s))"
    )
    return 0 if verdict == "OK" else 1


if __name__ == "__main__":
    raise SystemExit(main())
