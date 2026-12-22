from __future__ import annotations

import pytest

from compare_video import common_fraction


@pytest.mark.parametrize(
    ("sets", "expected"),
    [
        ([{"a", "b", "c"}, {"a", "b", "c"}], 1.0),
        ([{"a", "b"}, {"z", "a", "b"}, {"a", "b", "y"}], 1.0),
        ([{"a", "b", "c", "d"}, {"a", "b", "x", "y"}], 0.5),
        ([set(), {"a"}], 0.0),
    ],
)
def test_measures_fraction_of_packets_common_to_smallest_destination(
    sets: list[set[str]],
    expected: float,
) -> None:
    assert common_fraction(sets) == expected
