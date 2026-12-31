#!/usr/bin/env python3
"""Send a recorded transport stream over SRT at the pace of its clock marks.
Playback ends at the file end or the time limit, whichever comes first.
Usage: replay.py URI FILE SECONDS
"""
from __future__ import annotations

import sys

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst  # noqa: E402


def main() -> None:
    """Streams `FILE` to `URI` via `tsparse ! srtsink sync=true` for up to `SECONDS` s."""
    uri, path, seconds = sys.argv[1], sys.argv[2], float(sys.argv[3])
    Gst.init(None)
    pipeline = Gst.parse_launch(
        "filesrc name=file ! tsparse set-timestamps=true alignment=7 ! queue ! srtsink name=srt sync=true")
    pipeline.get_by_name("file").set_property("location", path)
    pipeline.get_by_name("srt").set_property("uri", uri)
    pipeline.set_state(Gst.State.PLAYING)
    message = pipeline.get_bus().timed_pop_filtered(
        int(seconds * Gst.SECOND), Gst.MessageType.ERROR | Gst.MessageType.EOS)
    pipeline.set_state(Gst.State.NULL)
    if message and message.type == Gst.MessageType.ERROR:
        sys.exit(str(message.parse_error()))


if __name__ == "__main__":
    main()
