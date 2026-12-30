#!/usr/bin/env python3
"""Connects to an SRT listener and never sends a byte, like an encoder left on standby.

Usage: silent_client.py URI
Used by `run.py`'s `waiting_peers` scenario to verify `bme-engine` drops silent
callers after `FIRST_BYTES_TIMEOUT_MS` (5 s in `crates/engine/src/input/ingest.rs`).
"""
from __future__ import annotations

import sys

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst  # noqa: E402


def main() -> None:
    """Holds an idle SRT caller connection open for up to 60 s or until an error arrives."""
    Gst.init(None)
    pipeline = Gst.parse_launch("appsrc is-live=true ! srtsink name=srt wait-for-connection=false")
    pipeline.get_by_name("srt").set_property("uri", sys.argv[1])
    pipeline.set_state(Gst.State.PLAYING)
    pipeline.get_bus().timed_pop_filtered(60 * Gst.SECOND, Gst.MessageType.ERROR)
    pipeline.set_state(Gst.State.NULL)


if __name__ == "__main__":
    main()
