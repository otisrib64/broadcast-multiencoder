from __future__ import annotations

import argparse
from dataclasses import dataclass
from typing import TYPE_CHECKING, Final

if TYPE_CHECKING:
    from gi.repository import Gst

AUDIO_SAMPLE_RATE_HZ: Final[int] = 48_000
NANOSECONDS_PER_SECOND: Final[int] = 1_000_000_000
# 1024 = avenc_aac priming delay, validated on Oct 29 (sync +1.7 to 2.7 ms in 3/3 runs).
# History: Pad.set_offset on video was rejected (unstable sync); see docs/plan.md.
DEFAULT_AAC_DELAY_SAMPLES: Final[int] = 1_024


@dataclass(frozen=True)
class AacCompensation:
    samples: int
    audio_sample_rate_hz: int
    delay_ns: int

    @property
    def enabled(self) -> bool:
        return self.samples > 0


def non_negative_samples(value: str) -> int:
    try:
        samples = int(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be an integer") from error
    if samples < 0:
        raise argparse.ArgumentTypeError("must be greater than or equal to zero")
    return samples


def calculate_delay_ns(samples: int, audio_sample_rate_hz: int = AUDIO_SAMPLE_RATE_HZ) -> int:
    if samples < 0:
        raise ValueError("samples must be greater than or equal to zero")
    if audio_sample_rate_hz <= 0:
        raise ValueError("audio_sample_rate_hz must be greater than zero")
    numerator = samples * NANOSECONDS_PER_SECOND
    return (numerator + audio_sample_rate_hz // 2) // audio_sample_rate_hz


def compensated_pts(pts_ns: int, delay_ns: int) -> int | None:
    """AAC packet PTS without priming; None when the packet contains only priming."""
    if pts_ns < delay_ns:
        return None
    return pts_ns - delay_ns


def install_aac_compensation(identity: "Gst.Element", samples: int) -> AacCompensation:
    """Advance AAC packet PTS by the encoder priming delay.

    `identity` is an `identity signal-handoffs=true` element right after avenc_aac.
    In gst-python 1.26 the buffer is immutable in pad probes, but writable in handoff;
    the read-only probe drops priming-only packets before the identity element.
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
