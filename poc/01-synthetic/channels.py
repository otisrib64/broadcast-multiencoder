#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
from typing import Final, Literal

CHANNEL_FREQUENCIES_HZ: Final[tuple[int, ...]] = (
    211,
    307,
    401,
    503,
    601,
    701,
    809,
    907,
    1009,
    1103,
    1201,
    1301,
    1409,
    1511,
    1601,
    1709,
)
TONE_LEVEL_DBFS: Final[float] = -20.0
TONE_VOLUME_LINEAR: Final[float] = math.pow(10.0, TONE_LEVEL_DBFS / 20.0)

ExpectedKind = Literal["ref", "ts"]


def create_channel(number: int) -> dict[str, object]:
    frequency = CHANNEL_FREQUENCIES_HZ[number - 1]
    return {
        "name": str(number),
        "contributions": [
            {"freq_hz": frequency, "gain_db": TONE_LEVEL_DBFS},
        ],
    }


def create_expected(kind: ExpectedKind) -> dict[str, object]:
    if kind == "ref":
        tracks = [{"index": 0, "channels": [create_channel(i) for i in range(1, 17)]}]
        return {"tracks": tracks}

    tracks = [
        {
            "index": index,
            "channels": [create_channel(2 * index + 1), create_channel(2 * index + 2)],
        }
        for index in range(8)
    ]
    return {"tracks": tracks}


def write_expected(path: Path, kind: ExpectedKind) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    content = json.dumps(create_expected(kind), ensure_ascii=False, indent=2)
    path.write_text(f"{content}\n", encoding="utf-8")


def create_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="16-channel identity definitions for PoC 01")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(
        "--list-gst",
        action="store_true",
        help="print frequency and linear volume for the GStreamer pipeline",
    )
    group.add_argument("--generate", choices=("ref", "ts"), help="generate an expected.json file")
    parser.add_argument("--output", type=Path, help="output path used with --generate")
    return parser


def main() -> int:
    args = create_parser().parse_args()
    if args.list_gst:
        for frequency in CHANNEL_FREQUENCIES_HZ:
            print(f"{frequency} {TONE_VOLUME_LINEAR:.10f}")
        return 0

    if args.output is None:
        raise SystemExit("--output is required with --generate")

    write_expected(args.output, args.generate)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
