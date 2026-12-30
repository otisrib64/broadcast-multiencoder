"""Unit tests for flash detection and A/V marker pairing (measure_sync.py).

Covers the pure pairing and edge-handling logic offline without FFmpeg or media files.
The 16.683 ms fixture matches one frame at 59.94 fps (`1001 / 60` ms).
"""
from __future__ import annotations

import pytest

from measure_sync import detect_flashes, pair_events


def test_leaves_markers_cut_at_the_edges_unmatched() -> None:
    result = pair_events((2.0, 3.0, 4.0), (1.0, 2.0, 3.0), 16.683)

    assert result.offsets_ms == (0, 0)
    assert result.unmatched_flashes == (4.0,)
    assert result.unmatched_beeps == (1.0,)


def test_ignores_a_flash_that_was_on_before_the_recording() -> None:
    assert detect_flashes((255, 0, 0, 255, 0), (0.0, 0.1, 0.2, 0.3, 0.4)) == (0.3,)


@pytest.mark.parametrize(
    ("flashes", "beeps", "frame_period_ms", "expected"),
    (
        ((1.0, 2.0), (1.0, 2.0), 16.683, True),
        ((1.0, 2.0), (1.010, 2.010), 16.683, True),
        ((1.0, 2.0), (0.975, 1.975), 16.683, False),
        ((1.0,), (), 16.683, False),
    ),
    ids=("zero-offset", "plus-10-ms-offset", "minus-25-ms-offset", "unmatched-flash"),
)
def test_classifies_offsets_by_frame_period(
    flashes: tuple[float, ...],
    beeps: tuple[float, ...],
    frame_period_ms: float,
    expected: bool,
) -> None:
    result = pair_events(flashes, beeps, frame_period_ms)

    assert result.ok is expected
