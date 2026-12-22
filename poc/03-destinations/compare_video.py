#!/usr/bin/env python3
"""Verify that multiple destinations carry the SAME video bitstream (single encode).

Compares the hash of each video packet (ffmpeg framemd5 with -c copy). Destinations
may start on different keyframes; the criterion is the fraction of packets from the
smallest file present in all other files.
"""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path
from typing import Final

MIN_FRACTION: Final[float] = 0.95
TIMEOUT_SECONDS: Final[int] = 120


def common_fraction(sets: list[set[str]]) -> float:
    smallest = min(sets, key=len)
    if not smallest:
        return 0.0
    common = set.intersection(*sets)
    return len(common) / len(smallest)


def video_hashes(path: Path) -> set[str]:
    process = subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-i",
            str(path),
            "-map",
            "0:v:0",
            "-c",
            "copy",
            "-f",
            "framemd5",
            "-",
        ],
        capture_output=True,
        text=True,
        timeout=TIMEOUT_SECONDS,
    )
    if process.returncode != 0:
        raise RuntimeError(f"video hash for {path}: {process.stderr.strip()[-300:]}")
    lines = (line for line in process.stdout.splitlines() if line and not line.startswith("#"))
    # stream, dts, pts, duration, size, packet hash[, side data...]
    return {line.split(",")[5].strip() for line in lines}


def main() -> int:
    paths = [Path(arg) for arg in sys.argv[1:]]
    if len(paths) < 2:
        print("usage: compare_video.py FILE FILE [...]", file=sys.stderr)
        return 2
    try:
        hash_sets = [video_hashes(path) for path in paths]
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    fraction = common_fraction(hash_sets)
    print(
        f"Identical video packets across {len(paths)} destinations: {fraction:.1%} "
        f"(packets per destination: {[len(s) for s in hash_sets]})"
    )
    return 0 if fraction >= MIN_FRACTION else 1


if __name__ == "__main__":
    raise SystemExit(main())
