#!/usr/bin/env python3
"""Replay a recording over SRT and control how fast it catches up after a pause.
At speed 1 the delay stays. Higher speeds gradually reduce the backlog.
Usage: catch_up.py URI FILE SECONDS SPEED
"""
from __future__ import annotations

import sys
import time
from pathlib import Path
from typing import Final

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst  # noqa: E402

# Fixed size of an MPEG-TS packet, in bytes.
PACKET: Final[int] = 188
# SRT/UDP payload size: 7 TS packets (1316 bytes) fits inside a 1500-byte Ethernet MTU.
CHUNK: Final[int] = 7 * PACKET
# A gap this long counts as a stall.
STALL_S: Final[float] = 0.1


def pcr_s(packet: bytes) -> float | None:
    """Returns the 33-bit 90 kHz PCR base in seconds, or `None` if the packet carries no PCR."""
    if not (packet[3] & 0x20 and packet[4] >= 7 and packet[5] & 0x10):
        return None
    return (int.from_bytes(packet[6:10], "big") << 1 | packet[10] >> 7) / 90_000


def schedule(stream: bytes) -> list[tuple[int, float]]:
    """Pair each file offset with seconds since the first sender clock mark (PCR).
    Assumes the clock does not wrap during the recording.
    """
    marks = [(at, pcr) for at in range(0, len(stream), PACKET) if (pcr := pcr_s(stream[at:at + PACKET])) is not None]
    first_s = marks[0][1]
    chunks: list[tuple[int, float]] = []
    offset = marks[0][0]
    for (start, start_s), (end, end_s) in zip(marks, marks[1:]):
        while offset < end:
            chunks.append((offset, start_s - first_s + (end_s - start_s) * (offset - start) / (end - start)))
            offset += CHUNK
    return chunks


class Pace:
    """Media time that stops during a stall and then runs at `speed` until it is on time."""

    def __init__(self, speed: float) -> None:
        self.speed = speed
        self.started = self.last = time.monotonic()
        self.media_s = 0.0

    def wait(self, due_s: float) -> None:
        """Sleeps in 1 ms steps until tracked media time reaches `due_s` seconds."""
        while self._advance() < due_s:
            time.sleep(0.001)

    def _advance(self) -> float:
        now = time.monotonic()
        elapsed, self.last = now - self.last, now
        if elapsed < STALL_S:
            self.media_s = min(now - self.started, self.media_s + self.speed * elapsed)
        return self.media_s


def main() -> None:
    """Pushes `CHUNK`-sized TS buffers into `appsrc ! srtsink sync=false` following `Pace`."""
    uri, path, seconds, speed = sys.argv[1], Path(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4])
    Gst.init(None)
    pipeline = Gst.parse_launch("appsrc name=feed is-live=true format=time max-bytes=0 ! srtsink name=srt sync=false")
    pipeline.get_by_name("srt").set_property("uri", uri)
    pipeline.set_state(Gst.State.PLAYING)
    stream = path.read_bytes()
    chunks = schedule(stream)
    source, pace = pipeline.get_by_name("feed"), Pace(speed)
    for offset, due_s in chunks:
        if due_s > seconds:
            break
        pace.wait(due_s)
        source.emit("push-buffer", Gst.Buffer.new_wrapped(stream[offset:offset + CHUNK]))
    source.emit("end-of-stream")
    pipeline.get_bus().timed_pop_filtered(2 * Gst.SECOND, Gst.MessageType.ERROR | Gst.MessageType.EOS)
    pipeline.set_state(Gst.State.NULL)


if __name__ == "__main__":
    main()
