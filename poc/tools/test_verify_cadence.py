from __future__ import annotations

from fractions import Fraction

import pytest

from verify_cadence import Cadence, max_deviation_ticks, rate_from_vui

NTSC_60P = Fraction(60000, 1001)


@pytest.mark.parametrize(
    ("num_units", "time_scale", "expected"),
    [(1001, 120000, Fraction(60000, 1001)), (1001, 60000, Fraction(30000, 1001)), (1, 120, Fraction(60))],
)
def test_converts_vui_timing_to_frame_rate(num_units: int, time_scale: int, expected: Fraction) -> None:
    assert rate_from_vui(num_units, time_scale) == expected


@pytest.mark.parametrize(
    ("pts", "passes"),
    [
        ([0, 1501, 3003, 4504, 6006], True),
        ([0, 1501, 3003, 4503, 6006], True),
        ([0, 1501, 3003, 4480, 6006], True),
        ([0, 1501, 3003, 4400, 6006], False),
        ([0, 1501, 3003, 6006], False),
        ([2**33 - 3003, 2**33 - 1502, 0, 1501, 3003], True),
    ],
)
def test_evaluates_pts_jitter(pts: list[int], passes: bool) -> None:
    assert Cadence(NTSC_60P, max_deviation_ticks(pts, NTSC_60P)).ok(NTSC_60P) is passes


def test_rejects_vui_with_different_rate() -> None:
    assert Cadence(Fraction(60), 0.0).ok(NTSC_60P) is False
