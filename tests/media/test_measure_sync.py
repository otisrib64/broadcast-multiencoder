from __future__ import annotations

import pytest

from measure_sync import pair_events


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
