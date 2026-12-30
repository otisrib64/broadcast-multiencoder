"""Test tones that identify each of the 16 discrete audio channels.

Shared by sender.py, analyze_channels.py, and the end-to-end tests.
Each channel gets a distinct prime frequency between 211 and 1709 Hz, well below
the 3000 Hz sync beep in sender.py, so tones can be checked independently.
"""
from __future__ import annotations

import math
from typing import Final

# Prime sine frequencies (Hz) assigned to channels 1 through 16 in order (all below the 3000 Hz beep in sender.py).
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
# Nominal test tone level in dBFS (decibels relative to digital full scale, where 0 is clipping).
TONE_LEVEL_DBFS: Final[float] = -20.0
TONE_VOLUME_LINEAR: Final[float] = math.pow(10.0, TONE_LEVEL_DBFS / 20.0)


def create_channel(number: int) -> dict[str, object]:
    """Build the expected-channel spec dict for a 1-based channel number (1..16).

    Returns the JSON shape consumed by analyze_channels.py (`name` and one
    `contributions` entry with `freq_hz` in Hz and `gain_db` in dBFS).
    Raises IndexError if `number > 16` or `number < -15`; values in `-15..0`
    silently wrap around via negative indexing instead of raising.
    """
    frequency = CHANNEL_FREQUENCIES_HZ[number - 1]
    return {
        "name": str(number),
        "contributions": [
            {"freq_hz": frequency, "gain_db": TONE_LEVEL_DBFS},
        ],
    }
