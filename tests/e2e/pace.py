#!/usr/bin/env python3
"""Receives a transport stream over SRT and prints when each picture arrived and its PTS, in ms.

A process of its own, so that nothing else can disturb the reading. Usage: pace.py <srt uri>
Reads MPEG-TS 188-byte packets directly from `srtsrc` with a hardcoded 120 ms SRT latency.
"""
from __future__ import annotations

import sys
import time
from typing import Final

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

from transport import PACKET, TICKS_PER_MS  # noqa: E402

# MPEG-TS PES stream ID range assigned to video streams (0xE0..0xEF).
VIDEO_STREAM_IDS: Final[range] = range(0xE0, 0xF0)


def picture_pts_ms(packet: bytes) -> float | None:
    """Returns the 90 kHz video PES PTS in ms for a PUSI packet, or `None` otherwise.

    Blind spot: does not handle the 33-bit PTS wrap (~26.5 h).
    """
    starts_unit = packet[1] & 0x40
    header = 4 + (1 + packet[4] if packet[3] & 0x20 else 0)
    if not starts_unit or header + 14 > PACKET or packet[header : header + 3] != b"\0\0\1":
        return None
    if packet[header + 3] not in VIDEO_STREAM_IDS or not packet[header + 7] & 0x80:
        return None
    field = packet[header + 9 : header + 14]
    pts = (field[0] >> 1 & 7) << 30 | field[1] << 22 | (field[2] >> 1) << 15 | field[3] << 7 | field[4] >> 1
    return pts / TICKS_PER_MS


def print_pictures(_pad: Gst.Pad, info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
    """Pad probe printing `<monotonic_arrival_ms> <video_pts_ms>` for each video PES start in the buffer.

    Blind spot: timestamps arrival of the whole `srtsrc` buffer rather than per
    frame, and prints PTS (presentation order), so B-frames would appear reordered.
    """
    now_ms = time.monotonic() * 1000
    buffer = info.get_buffer()
    data = buffer.extract_dup(0, buffer.get_size())
    for start in range(0, len(data) - PACKET + 1, PACKET):
        pts_ms = picture_pts_ms(data[start : start + PACKET])
        if pts_ms is not None:
            print(f"{now_ms:.2f} {pts_ms:.2f}", flush=True)
    return Gst.PadProbeReturn.OK


def main() -> None:
    """Runs `srtsrc latency=120 ! fakesink sync=false` with the pacing probe until killed."""
    Gst.init(None)
    pipeline = Gst.parse_launch(f'srtsrc name=in uri="{sys.argv[1]}" latency=120 ! fakesink sync=false')
    pipeline.get_by_name("in").get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, print_pictures)
    pipeline.set_state(Gst.State.PLAYING)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
