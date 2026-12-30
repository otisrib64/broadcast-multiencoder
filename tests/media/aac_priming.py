"""AAC priming-delay compensation for the synthetic GStreamer sender.

AAC encoders pad the start of the stream with initial priming samples (encoder lookahead
and overlap), which shifts audio packet timestamps late relative to video unless compensated.
Used by sender.py right after each avenc_aac element; assumes a 48 kHz sample rate.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from typing import TYPE_CHECKING, Final

if TYPE_CHECKING:
    from gi.repository import Gst

AUDIO_SAMPLE_RATE_HZ: Final[int] = 48_000
NANOSECONDS_PER_SECOND: Final[int] = 1_000_000_000
# Priming of avenc_aac: one AAC-LC frame (21.333 ms at 48 kHz).
# Shifting the video pad instead (Pad.set_offset) makes the muxer unstable.
DEFAULT_AAC_DELAY_SAMPLES: Final[int] = 1_024


@dataclass(frozen=True)
class AacCompensation:
    """Resolved AAC priming compensation settings.

    `samples` is the priming length removed (samples per channel);
    `audio_sample_rate_hz` is the rate used to convert to time (Hz);
    `delay_ns` is the subtracted timestamp shift (ns).
    """
    samples: int
    audio_sample_rate_hz: int
    delay_ns: int

    @property
    def enabled(self) -> bool:
        """True when a positive priming delay is configured to be removed."""
        return self.samples > 0


def non_negative_samples(value: str) -> int:
    """Parse an argparse value as a non-negative integer sample count.

    Raises argparse.ArgumentTypeError if `value` is not an integer or is negative.
    """
    try:
        samples = int(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be an integer") from error
    if samples < 0:
        raise argparse.ArgumentTypeError("must be greater than or equal to zero")
    return samples


def calculate_delay_ns(samples: int, audio_sample_rate_hz: int = AUDIO_SAMPLE_RATE_HZ) -> int:
    """Convert a sample count to nanoseconds, rounded to the nearest integer.

    Raises ValueError if `samples` is negative or `audio_sample_rate_hz` is not positive.
    """
    if samples < 0:
        raise ValueError("samples must be greater than or equal to zero")
    if audio_sample_rate_hz <= 0:
        raise ValueError("audio_sample_rate_hz must be greater than zero")
    numerator = samples * NANOSECONDS_PER_SECOND
    return (numerator + audio_sample_rate_hz // 2) // audio_sample_rate_hz


def compensated_pts(pts_ns: int, delay_ns: int) -> int | None:
    """AAC packet PTS without priming; None when the packet contains only priming.

    PTS (Presentation Timestamp) is when a decoded frame or audio unit should play (ns).
    """
    if pts_ns < delay_ns:
        return None
    return pts_ns - delay_ns


def install_aac_compensation(identity: "Gst.Element", samples: int) -> AacCompensation:
    """Advance AAC packet PTS by the encoder priming delay.

    `identity` is an `identity signal-handoffs=true` element right after avenc_aac.
    In gst-python 1.26 the buffer is immutable in pad probes, but writable in handoff;
    the read-only probe drops priming-only packets before the identity element.

    Also copies the adjusted PTS into DTS (Decode Timestamp, when the packet is fed
    to the decoder; equal to PTS for AAC because audio frames have no reordering).
    Returns the resolved AacCompensation. Raises ValueError if `samples < 0`, or
    RuntimeError if `identity` has no sink pad.
    Note: does not guard against an unset buffer PTS (GST_CLOCK_TIME_NONE).
    """
    from gi.repository import Gst

    compensation = AacCompensation(samples, AUDIO_SAMPLE_RATE_HZ, calculate_delay_ns(samples))
    if not compensation.enabled:
        return compensation

    def drop_priming(_pad: Gst.Pad, info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
        buffer = info.get_buffer()
        if buffer is None or compensated_pts(buffer.pts, compensation.delay_ns) is None:
            return Gst.PadProbeReturn.DROP
        return Gst.PadProbeReturn.OK

    def advance_pts(_element: Gst.Element, buffer: Gst.Buffer) -> None:
        new_pts = compensated_pts(buffer.pts, compensation.delay_ns)
        if new_pts is not None:
            buffer.pts = new_pts
            buffer.dts = new_pts

    sink_pad = identity.get_static_pad("sink")
    if sink_pad is None:
        raise RuntimeError(f"{identity.name}: missing sink pad")
    sink_pad.add_probe(Gst.PadProbeType.BUFFER, drop_priming)
    identity.set_property("signal-handoffs", True)
    identity.connect("handoff", advance_pts)
    return compensation
