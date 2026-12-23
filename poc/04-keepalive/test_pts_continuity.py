"""Unit tests for Stage 7 PTS continuity and fallbackswitch transition validator."""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pts_continuity import (  # noqa: E402
    PTS_CYCLE,
    TICKS_90KHZ,
    ContinuityError,
    TransitionReport,
    analyze_pts_series,
    parse_transition_events,
    unwrap_pts,
)


def _ticks(ms: float) -> int:
    return int(round(ms * TICKS_90KHZ / 1000.0))


def test_accepts_continuous_30fps_stream_across_33bit_wraparound() -> None:
    start = PTS_CYCLE - _ticks(500.0)
    step = _ticks(1000.0 / 30.0)  # 3000 ticks = 33.33 ms
    pts = [(start + i * step) % PTS_CYCLE for i in range(330)]  # ~11 s

    report = analyze_pts_series("video", pts)

    assert report.backward_jumps == 0
    assert report.max_gap_ms == pytest.approx(33.33, abs=0.5)
    assert report.duration_ms > 10_500.0
    assert report.passes(max_allowed_gap_ms=250.0, min_duration_ms=9_000.0)


def test_rejects_backward_pts_jump_on_fallback_recovery() -> None:
    step = _ticks(33.333)
    pts = [i * step for i in range(100)]
    # Inject a 50 ms backward jump (simulating fallbackswitch recovery timestamp overlap)
    pts.append(pts[-1] - _ticks(50.0))
    pts.extend([pts[-1] + (i + 1) * step for i in range(250)])

    report = analyze_pts_series("video", pts)

    assert report.backward_jumps == 1
    assert report.worst_backward_ms == pytest.approx(50.0, abs=0.5)
    assert not report.passes(max_allowed_gap_ms=250.0, min_duration_ms=9_000.0)


def test_rejects_large_outage_gap_when_fallback_did_not_bridge() -> None:
    step = _ticks(33.333)
    before = [i * step for i in range(90)]  # 0..3s
    # 4 second hole where no frames were produced
    after = [before[-1] + _ticks(4000.0) + i * step for i in range(180)]

    report = analyze_pts_series("video", before + after)

    assert report.backward_jumps == 0
    assert report.max_gap_ms == pytest.approx(4000.0, abs=1.0)
    assert not report.passes(max_allowed_gap_ms=250.0, min_duration_ms=9_000.0)


def test_rejects_stream_shorter_than_expected_duration() -> None:
    step = _ticks(33.333)
    pts = [i * step for i in range(90)]  # 3 seconds only

    report = analyze_pts_series("video", pts)

    assert not report.passes(max_allowed_gap_ms=250.0, min_duration_ms=9_000.0)


def test_raises_continuity_error_when_fewer_than_two_packets() -> None:
    with pytest.raises(ContinuityError, match="fewer than 2"):
        analyze_pts_series("audio", [90_000])


def test_unwrap_pts_handles_empty_sequence() -> None:
    assert unwrap_pts([]) == []


@pytest.mark.parametrize(
    ("roles", "expected"),
    [
        (("primary", "fallback", "primary"), True),
        (("primary", "primary", "fallback", "fallback", "primary"), True),
        (("fallback", "primary", "fallback", "primary"), True),
        (("primary", "fallback"), False),
        (("primary",), False),
        ((), False),
    ],
)
def test_detects_full_failover_and_recovery_cycle(
    roles: tuple[str, ...], expected: bool
) -> None:
    report = TransitionReport(stream="video", transitions=roles)
    assert report.has_failover_and_recovery() is expected


def test_parses_jsonl_transition_events_ignoring_non_json_lines() -> None:
    lines = [
        "GStreamer debug line ignored",
        json.dumps({"event": "keepalive_start", "duration_s": 12}),
        json.dumps({"event": "fallbackswitch_active", "stream": "video", "role": "primary"}),
        json.dumps({"event": "fallbackswitch_active", "stream": "audio", "role": "primary"}),
        json.dumps({"event": "fallbackswitch_active", "stream": "video", "role": "fallback"}),
        json.dumps({"event": "fallbackswitch_active", "stream": "audio", "role": "fallback"}),
        json.dumps({"event": "fallbackswitch_active", "stream": "video", "role": "primary"}),
        json.dumps({"event": "fallbackswitch_active", "stream": "audio", "role": "primary"}),
    ]

    parsed = parse_transition_events(lines)

    assert parsed["video"].has_failover_and_recovery()
    assert parsed["audio"].has_failover_and_recovery()
