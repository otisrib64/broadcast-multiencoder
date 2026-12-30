#!/usr/bin/env python3
"""SRT sender that announces its audio tracks one by one, lowest PID last.

A busy encoder does this by accident; each new track rewrites the PMT and renumbers the others.
Usage: growing_sender.py URI HEIGHT SECONDS
PMT (Program Map Table) lists the elementary-stream PIDs belonging to an MPEG-TS program.
"""
from __future__ import annotations

import sys
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst  # noqa: E402

from rig import create_channel  # noqa: E402

# MPEG-TS PID of the first audio track (video uses `FIRST_AUDIO_PID - 1` = 0x100).
FIRST_AUDIO_PID = 0x101
# Total stereo AAC tracks added over the life of the session.
TRACKS = 4
# Delay (s) between adding each consecutive audio track in reverse PID order.
INTERVAL_S = 0.6


def add_track(pipeline: Gst.Pipeline, track: int) -> None:
    """Dynamically attaches stereo AAC `track` (0-based) to `mux` with its identifying prime tones."""
    tones = "".join(
        f"audiotestsrc is-live=true freq={create_channel(2 * track + side + 1)['contributions'][0]['freq_hz']} volume=0.1 "
        f"! audio/x-raw,rate=48000,channels=1,channel-mask=(bitmask)0x{side + 1} ! queue ! i.sink_{side} " for side in (0, 1))
    branch = Gst.parse_bin_from_description(
        f"{tones} interleave name=i channel-positions-from-input=true ! audioconvert ! avenc_aac ! aacparse ! queue name=out", True)
    pipeline.add(branch)
    mux_pad = pipeline.get_by_name("mux").request_pad_simple(f"sink_{FIRST_AUDIO_PID + track}")
    branch.get_static_pad("src").link(mux_pad)
    branch.sync_state_with_parent()


def main() -> None:
    """Streams live 59.94p H.264 over SRT; attaches track 3 before `PLAYING`, then tracks 2, 1, 0 every `INTERVAL_S` s."""
    uri, height, seconds = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
    Gst.init(None)
    pipeline = Gst.parse_launch(
        f"videotestsrc is-live=true pattern=white ! video/x-raw,format=I420,width={height * 16 // 9},height={height},"
        "framerate=60000/1001 ! x264enc tune=zerolatency speed-preset=ultrafast bitrate=4000 key-int-max=60 "
        f"! h264parse config-interval=-1 ! queue ! mux.sink_{FIRST_AUDIO_PID - 1} "
        "mpegtsmux name=mux alignment=7 ! queue ! srtsink name=srt sync=false")
    pipeline.get_by_name("srt").set_property("uri", uri)
    add_track(pipeline, TRACKS - 1)
    pipeline.set_state(Gst.State.PLAYING)
    started = time.monotonic()
    for track in reversed(range(TRACKS - 1)):
        time.sleep(INTERVAL_S)
        add_track(pipeline, track)
    message = pipeline.get_bus().timed_pop_filtered(
        int(max(0.0, seconds - (time.monotonic() - started)) * Gst.SECOND), Gst.MessageType.ERROR)
    if message:
        sys.exit(str(message.parse_error()))
    pipeline.set_state(Gst.State.NULL)


if __name__ == "__main__":
    main()
