#!/usr/bin/env python3
"""Validate MPEG-TS PTS continuity and fallbackswitch transitions for Stage 7 keep-alive.

Checks both video and audio packet streams for:
  1. Zero backward PTS jumps after 33-bit MPEG-TS wraparound unwrapping
     (guards against fallbackswitch recovery timestamp regressions).
  2. Maximum inter-packet PTS gap below threshold (proves fallback bridged the outage).
  3. Total spanned duration meets the minimum expected window.
  4. Optional JSON event log verification confirming primary -> fallback -> primary cycle.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Final

TICKS_90KHZ: Final[int] = 90_000
PTS_CYCLE: Final[int] = 2**33
TIMEOUT_SECONDS: Final[int] = 120


class ContinuityError(RuntimeError):
    pass


@dataclass(frozen=True)
class StreamContinuity:
    stream: str
    packet_count: int
    duration_ms: float
    max_gap_ms: float
    backward_jumps: int
    worst_backward_ms: float
    backward_samples: tuple[tuple[int, float], ...] = ()

    def passes(self, max_allowed_gap_ms: float, min_duration_ms: float) -> bool:
        return (
            self.packet_count >= 2
            and self.backward_jumps == 0
            and self.max_gap_ms <= max_allowed_gap_ms
            and self.duration_ms >= min_duration_ms
        )


@dataclass(frozen=True)
class TransitionReport:
    stream: str
    transitions: tuple[str, ...]

    def has_failover_and_recovery(self) -> bool:
        """Confirm stream transitioned primary -> fallback -> primary at least once."""
        state = 0
        for role in self.transitions:
            if state == 0 and role == "primary":
                state = 1
            elif state == 1 and role == "fallback":
                state = 2
            elif state == 2 and role == "primary":
                return True
        return False


def unwrap_pts(pts: list[int]) -> list[int]:
    """Unwrap 33-bit MPEG-TS PTS values into a continuous integer timeline."""
    if not pts:
        return []
    unwrapped = [pts[0]]
    half_cycle = PTS_CYCLE // 2
    for previous, current in zip(pts, pts[1:]):
        delta = (current - previous) % PTS_CYCLE
        if delta >= half_cycle:
            delta -= PTS_CYCLE
        unwrapped.append(unwrapped[-1] + delta)
    return unwrapped


def analyze_pts_series(stream: str, raw_pts: list[int], timebase_hz: int = TICKS_90KHZ) -> StreamContinuity:
    """Measure duration, maximum gap, and backward jumps on a PTS sequence."""
    if len(raw_pts) < 2:
        raise ContinuityError(f"{stream}: fewer than 2 packets with PTS")

    unwrapped = unwrap_pts(raw_pts)
    deltas = [curr - prev for prev, curr in zip(unwrapped, unwrapped[1:])]
    ticks_to_ms = 1000.0 / timebase_hz

    backward_deltas = [d for d in deltas if d < 0]
    backward_samples = tuple(
        (idx + 1, round(delta * ticks_to_ms, 2))
        for idx, delta in enumerate(deltas)
        if delta < 0
    )[:5]
    positive_deltas = [d for d in deltas if d >= 0]
    worst_backward_ms = abs(min(backward_deltas)) * ticks_to_ms if backward_deltas else 0.0
    max_gap_ms = max(positive_deltas, default=0) * ticks_to_ms
    duration_ms = (unwrapped[-1] - unwrapped[0]) * ticks_to_ms

    return StreamContinuity(
        stream=stream,
        packet_count=len(raw_pts),
        duration_ms=duration_ms,
        max_gap_ms=max_gap_ms,
        backward_jumps=len(backward_deltas),
        worst_backward_ms=worst_backward_ms,
        backward_samples=backward_samples,
    )


def read_stream_pts(path: Path, stream_selector: str) -> list[int]:
    """Read packet PTS values from a media file via ffprobe."""
    command = [
        "ffprobe",
        "-v",
        "error",
        "-select_streams",
        stream_selector,
        "-show_entries",
        "packet=pts",
        "-of",
        "csv=p=0",
        str(path),
    ]
    try:
        proc = subprocess.run(command, capture_output=True, text=True, timeout=TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ContinuityError(f"ffprobe {stream_selector}: {error}") from error
    if proc.returncode != 0:
        raise ContinuityError(f"ffprobe {stream_selector}: {proc.stderr.strip()[-300:]}")

    values = (line.strip().rstrip(",") for line in proc.stdout.splitlines())
    return [int(v) for v in values if v.lstrip("-").isdigit()]


def parse_transition_events(log_lines: list[str]) -> dict[str, TransitionReport]:
    """Extract fallbackswitch active-pad role transitions per stream from JSONL logs."""
    by_stream: dict[str, list[str]] = {}
    for line in log_lines:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            payload = json.loads(line)
        except json.JSONDecodeError:
            continue
        if payload.get("event") != "fallbackswitch_active":
            continue
        stream = payload.get("stream")
        role = payload.get("role")
        if isinstance(stream, str) and isinstance(role, str):
            by_stream.setdefault(stream, []).append(role)
    return {
        stream: TransitionReport(stream=stream, transitions=tuple(roles))
        for stream, roles in by_stream.items()
    }


def _print_stream_report(report: StreamContinuity, ok: bool) -> None:
    status = "OK" if ok else "FAIL"
    detail = ""
    if report.backward_samples:
        sample_str = ", ".join(f"pkt#{idx}:{delta:+.2f}ms" for idx, delta in report.backward_samples)
        detail = f" jumps=[{sample_str}]"
    print(
        f"[{status}] {report.stream}: packets={report.packet_count} "
        f"duration={report.duration_ms / 1000.0:.2f}s "
        f"max_gap={report.max_gap_ms:.1f}ms "
        f"backward_jumps={report.backward_jumps} "
        f"(worst={report.worst_backward_ms:.2f}ms){detail}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media_file", type=Path)
    parser.add_argument("--max-gap-ms", type=float, default=250.0)
    parser.add_argument("--min-duration-s", type=float, default=9.0)
    parser.add_argument(
        "--events-log",
        type=Path,
        default=None,
        help="optional JSONL log from keepalive_poc.py to verify failover & recovery",
    )
    args = parser.parse_args()

    min_duration_ms = args.min_duration_s * 1000.0
    all_ok = True

    try:
        for label, selector in (("video", "v:0"), ("audio", "a:0")):
            pts = read_stream_pts(args.media_file, selector)
            report = analyze_pts_series(label, pts)
            ok = report.passes(args.max_gap_ms, min_duration_ms)
            _print_stream_report(report, ok)
            all_ok = all_ok and ok
    except ContinuityError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2

    if args.events_log is not None:
        reports = parse_transition_events(args.events_log.read_text(encoding="utf-8").splitlines())
        for stream in ("video", "audio"):
            tr = reports.get(stream, TransitionReport(stream=stream, transitions=()))
            ok = tr.has_failover_and_recovery()
            status = "OK" if ok else "FAIL"
            print(f"[{status}] transitions ({stream}): {' -> '.join(tr.transitions) or 'none'}")
            all_ok = all_ok and ok

    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
