"""Unit tests for FFT channel-identity and gain classification (analyze_channels.py).

Tests loss, swap, unwanted sum, leakage, and AAC tolerance logic on synthesized 48 kHz
PCM without invoking FFmpeg. `DURATION_SECONDS = 1.5` leaves 1.0 s after skipping the
0.5 s startup transient (`INITIAL_SKIP_SECONDS`).
"""
from __future__ import annotations

from dataclasses import dataclass

import numpy as np
import pytest

from analyze_channels import (
    Expected,
    ExpectedChannel,
    ExpectedContribution,
    ExpectedTrack,
    Issue,
    TrackSamples,
    analyze_samples,
)

SAMPLE_RATE = 48_000
DURATION_SECONDS = 1.5
CHANNEL_1_FREQ = 211
CHANNEL_2_FREQ = 307
UNEXPECTED_FREQ = 601

Tone = tuple[int, float]
Signals = tuple[tuple[Tone, ...], ...]


@dataclass(frozen=True)
class Scenario:
    signals: Signals
    issues: tuple[tuple[Issue, ...], ...]


def create_expected() -> Expected:
    """Build a 2-channel expected spec at -20 dBFS using CHANNEL_1_FREQ and CHANNEL_2_FREQ."""
    channels = (
        ExpectedChannel("1", (ExpectedContribution(CHANNEL_1_FREQ, -20.0),)),
        ExpectedChannel("2", (ExpectedContribution(CHANNEL_2_FREQ, -20.0),)),
    )
    return Expected((ExpectedTrack(0, channels),))


def synthesize_channel(tones: tuple[Tone, ...]) -> np.ndarray:
    """Generate 1.5 s of 48 kHz float32 PCM summing the given `(freq_hz, level_dbfs)` sines."""
    timestamps = np.arange(round(SAMPLE_RATE * DURATION_SECONDS), dtype=np.float64) / SAMPLE_RATE
    signal = sum(
        np.power(10.0, level_dbfs / 20.0) * np.sin(2.0 * np.pi * frequency * timestamps)
        for frequency, level_dbfs in tones
    )
    if isinstance(signal, int):
        return np.zeros(timestamps.size, dtype=np.float32)
    return signal.astype(np.float32)


def create_samples(signals: Signals, codec: str = "pcm_s24le") -> TrackSamples:
    channels = tuple(synthesize_channel(tones) for tones in signals)
    return TrackSamples(0, codec, SAMPLE_RATE, np.column_stack(channels))


SCENARIOS = (
    pytest.param(
        Scenario(
            signals=(((CHANNEL_1_FREQ, -20.0),), ((CHANNEL_2_FREQ, -20.0),)),
            issues=((), ()),
        ),
        id="accepts-valid-channel",
    ),
    pytest.param(
        Scenario(
            signals=(((CHANNEL_2_FREQ, -20.0),), ((CHANNEL_1_FREQ, -20.0),)),
            issues=(("swap",), ("swap",)),
        ),
        id="detects-channel-swap",
    ),
    pytest.param(
        Scenario(
            signals=(
                ((CHANNEL_1_FREQ, -20.0), (CHANNEL_2_FREQ, -20.0)),
                ((CHANNEL_2_FREQ, -20.0),),
            ),
            issues=(("unwanted sum",), ()),
        ),
        id="detects-unwanted-sum",
    ),
    pytest.param(
        Scenario(
            signals=(
                ((CHANNEL_1_FREQ, -20.0), (UNEXPECTED_FREQ, -26.0)),
                ((CHANNEL_2_FREQ, -20.0),),
            ),
            issues=(("unwanted sum",), ()),
        ),
        id="detects-a-channel-that-nobody-expects",
    ),
    pytest.param(
        Scenario(
            signals=((), ((CHANNEL_2_FREQ, -20.0),)),
            issues=(("loss",), ()),
        ),
        id="detects-signal-loss",
    ),
    pytest.param(
        Scenario(
            signals=(((CHANNEL_1_FREQ, -23.0),), ((CHANNEL_2_FREQ, -20.0),)),
            issues=(("gain out of range",), ()),
        ),
        id="detects-gain-out-of-range",
    ),
    pytest.param(
        Scenario(
            signals=(
                ((CHANNEL_1_FREQ, -20.0), (CHANNEL_2_FREQ, -50.0)),
                ((CHANNEL_2_FREQ, -20.0),),
            ),
            issues=(("unwanted sum",), ()),
        ),
        id="rejects-minus-50-dbfs-leakage",
    ),
    pytest.param(
        Scenario(
            signals=(
                ((CHANNEL_1_FREQ, -20.0), (CHANNEL_2_FREQ, -70.0)),
                ((CHANNEL_2_FREQ, -20.0),),
            ),
            issues=((), ()),
        ),
        id="accepts-minus-70-dbfs-leakage",
    ),
)


@pytest.mark.parametrize("scenario", SCENARIOS)
def test_classifies_channel_scenarios(scenario: Scenario) -> None:
    results = analyze_samples((create_samples(scenario.signals),), create_expected())
    assert tuple(result.issues for result in results) == scenario.issues


def test_applies_default_aac_tolerance() -> None:
    signals = (((CHANNEL_1_FREQ, -20.7),), ((CHANNEL_2_FREQ, -20.0),))
    results = analyze_samples((create_samples(signals, codec="aac"),), create_expected())
    assert all(result.ok for result in results)
