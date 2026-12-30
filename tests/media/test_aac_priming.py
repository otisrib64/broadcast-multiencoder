"""Unit tests for AAC priming delay calculation and PTS adjustment (aac_priming.py).

Verifies the nanosecond rounding and drop-or-shift math used by sender.py before any
GStreamer pipeline runs. At 48 kHz, the default 1,024-sample AAC-LC priming frame
equals 21,333,333 ns (~21.33 ms).
"""
from __future__ import annotations

import pytest

from aac_priming import calculate_delay_ns, compensated_pts


def test_calculates_default_priming_in_nanoseconds() -> None:
    assert calculate_delay_ns(1_024) == 21_333_333


@pytest.mark.parametrize(
    ("pts_ns", "expected"),
    [(0, None), (21_333_332, None), (21_333_333, 0), (42_666_666, 21_333_333)],
)
def test_advances_pts_and_drops_priming_only_packets(pts_ns: int, expected: int | None) -> None:
    assert compensated_pts(pts_ns, 21_333_333) == expected


def test_rejects_negative_sample_count() -> None:
    with pytest.raises(ValueError, match="greater than or equal to zero"):
        calculate_delay_ns(-1)
