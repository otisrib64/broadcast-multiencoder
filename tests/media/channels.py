"""Give each of the 16 input channels a distinct tone.
The receiver can tell them apart even after the sender mixes them.
All are below the 3000 Hz beep used to check timing.
"""
from __future__ import annotations

import math
from typing import Final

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
# Levels in dBFS are relative to the largest representable full-scale signal.
TONE_LEVEL_DBFS: Final[float] = -20.0
TONE_VOLUME_LINEAR: Final[float] = math.pow(10.0, TONE_LEVEL_DBFS / 20.0)


def create_channel(number: int) -> dict[str, object]:
    """Describe the expected tone for a channel numbered 1 to 16.
    Callers must check the range. Zero would select the last tone.
    """
    frequency = CHANNEL_FREQUENCIES_HZ[number - 1]
    return {
        "name": str(number),
        "contributions": [
            {"freq_hz": frequency, "gain_db": TONE_LEVEL_DBFS},
        ],
    }
