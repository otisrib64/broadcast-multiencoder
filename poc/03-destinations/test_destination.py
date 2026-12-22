from __future__ import annotations

import pytest

gi = pytest.importorskip("gi")

from destination import next_backoff_s  # noqa: E402


@pytest.mark.parametrize(
    ("attempt", "random_draw", "expected"),
    [
        (1, 0.5, 1.0),
        (2, 0.5, 2.0),
        (3, 0.5, 4.0),
        (6, 0.5, 30.0),
        (20, 0.5, 30.0),
        (1, 0.0, 0.8),
        (1, 1.0, 1.2),
    ],
)
def test_calculates_exponential_backoff_with_cap_and_jitter(
    attempt: int,
    random_draw: float,
    expected: float,
) -> None:
    assert next_backoff_s(attempt, random_draw) == pytest.approx(expected)
