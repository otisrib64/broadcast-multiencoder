#!/usr/bin/env python3
"""Measures glass-to-glass latency and the cost of N concurrent engines.

Usage: bench.py [--encoder x264|openh264|nvenc] [--engines N] [--seconds S] [--json FILE]

Latency is taken in one process with one clock: from the raw frame leaving the test source to
the same frame decoded from the engine's SRT output. It includes both SRT latency windows and
the source's own encoder.
"""
from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstApp", "1.0")
from gi.repository import Gst, GstApp  # noqa: E402,F401

from rig import PASSPHRASE, Rig  # noqa: E402

# SRT (Secure Reliable Transport) jitter/retransmit latency windows in ms (default Rig uses 200 ms in, 120 ms out).
SRT_INPUT_MS = 200
SRT_OUTPUT_MS = 120
# Number of stereo AAC audio tracks synthesized into the pre-recorded load-test feed.
INPUT_TRACKS = 8
# 8-bit grayscale luma (0..255) threshold sampled at byte `size // 2` (pixel (0, 9) of 32x18 GRAY8).
FLASH_LUMA = 200
# Longer than any plausible latency, so a received flash pairs with only one sent flash.
FLASH_PERIOD_FRAMES = 180
# Linux scheduler ticks per second used to convert /proc/<pid>/stat CPU counters to seconds.
CLOCK_TICKS = os.sysconf("SC_CLK_TCK")


class LatencyProbe:
    """Flashing source into the engine and a decoder on its output, on the same clock."""

    def __init__(self, rig: Rig) -> None:
        self.sent: list[float] = []
        self.seen: list[float] = []
        source = (
            "videotestsrc is-live=true pattern=black ! videobalance name=flash "
            "! video/x-raw,format=I420,width=1920,height=1080,framerate=60000/1001 ! identity name=tap "
            "! x264enc tune=zerolatency speed-preset=ultrafast bitrate=8000 key-int-max=60 "
            "! h264parse config-interval=-1 ! mux. "
            "audiotestsrc is-live=true volume=0.1 ! audio/x-raw,rate=48000,channels=2 ! avenc_aac ! aacparse ! mux. "
            f'mpegtsmux name=mux alignment=7 ! srtsink uri="srt://127.0.0.1:{rig.in_port}?mode=caller" '
            f"passphrase={PASSPHRASE} sync=false"
        )
        sink = (
            f'srtsrc uri="srt://127.0.0.1:{rig.srt_port}?mode=listener" passphrase={PASSPHRASE} latency={SRT_OUTPUT_MS} '
            "! tsdemux ! h264parse ! avdec_h264 max-threads=1 ! videoscale ! videoconvert "
            "! video/x-raw,format=GRAY8,width=32,height=18 ! appsink name=out sync=false emit-signals=true"
        )
        self.receiver = Gst.parse_launch(sink)
        self.sender = Gst.parse_launch(source)
        self.receiver.get_by_name("out").connect("new-sample", self._on_received)
        self.sender.get_by_name("tap").get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, self._on_sent)
        self.balance = self.sender.get_by_name("flash")
        self.frames = 0
        self.was_bright = False

    def _on_sent(self, _pad: Gst.Pad, _info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
        # `tap` sits downstream of `flash`, so the timestamp is captured when the brightened
        # frame (armed on the previous call) leaves `tap`, right before resetting brightness to 0.0.
        if self.frames % FLASH_PERIOD_FRAMES == 31:
            self.sent.append(time.monotonic())
        self.frames += 1
        # Set for the next frame: exactly one white frame per period.
        self.balance.set_property("brightness", 1.0 if self.frames % FLASH_PERIOD_FRAMES == 31 else 0.0)
        return Gst.PadProbeReturn.OK

    def _on_received(self, sink: GstApp.AppSink) -> Gst.FlowReturn:
        now = time.monotonic()
        buffer = sink.emit("pull-sample").get_buffer()
        is_bright = buffer.extract_dup(buffer.get_size() // 2, 1)[0] > FLASH_LUMA
        if is_bright and not self.was_bright:
            self.seen.append(now)
        self.was_bright = is_bright
        return Gst.FlowReturn.OK

    def latencies_ms(self) -> list[float]:
        """Compute glass-to-glass latency (ms) by pairing each seen flash with the prior sent flash.

        Proves: end-to-end video pipeline latency including source x264enc, both SRT windows
        (320 ms combined), engine, and decoder.
        Unit: milliseconds (ms); clock: `time.monotonic()` in one process.
        Blind spots: checks only byte `size // 2` (pixel (0, 9), left edge of row 9 in a 32x18
        GRAY8 frame, not center pixel (16, 9) at byte 304), ignores audio latency and A/V skew,
        and assumes true latency is strictly less than FLASH_PERIOD_FRAMES (~3.0 s).
        """
        pairs = ((max((s for s in self.sent if s < seen), default=None), seen) for seen in self.seen)
        return [(seen - sent) * 1000 for sent, seen in pairs if sent is not None]


def record_feed(path: Path, seconds: float) -> None:
    """Encodes an 8-track 1080p59.94 feed ahead of time.

    A live test source would compete with the engines for CPU, fall behind real time, and make
    healthy engines look like they drop frames.
    """
    tones = [f"sine=frequency={400 + 100 * n}:sample_rate=48000" for n in range(INPUT_TRACKS)]
    inputs = [arg for tone in tones for arg in ("-f", "lavfi", "-i", tone)]
    maps = [arg for n in range(INPUT_TRACKS + 1) for arg in ("-map", str(n))]
    subprocess.run(
        ["ffmpeg", "-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=60000/1001", *inputs, *maps,
         "-t", str(seconds), "-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-g", "60",
         "-b:v", "8M", "-maxrate", "8M", "-bufsize", "8M", "-c:a", "aac", "-ac", "2", str(path)],
        check=True, timeout=120)


def replay_feed(path: Path, rig: Rig) -> subprocess.Popen[bytes]:
    """Stream a pre-recorded MPEG-TS file in real time (`-re`) to `rig`'s SRT input via FFmpeg.

    Returns the running Popen handle; caller must terminate and reap it.
    """
    uri = f"srt://127.0.0.1:{rig.in_port}?mode=caller&passphrase={PASSPHRASE}&pkt_size=1316"
    return subprocess.Popen(["ffmpeg", "-v", "error", "-re", "-i", str(path), "-map", "0", "-c", "copy",
                             "-f", "mpegts", uri], stderr=subprocess.DEVNULL)


def cpu_seconds(pid: int) -> float:
    """Return cumulative user + kernel CPU time (s) for process `pid` from `/proc/<pid>/stat`.

    Fields `[11]` and `[12]` after the process `comm` field are `utime` and `stime` ticks.
    """
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / CLOCK_TICKS


def measure_latency(encoder: str, seconds: float) -> dict[str, float]:
    """Run one engine with LatencyProbe for `seconds` (s) and return min/median/max latency (ms).

    Drops the first flash sample as warmup. Includes SRT_INPUT_MS + SRT_OUTPUT_MS (320 ms).
    Note: `main()` calls this with a hardcoded 20 s rather than `--seconds`.
    """
    with Rig("bench_latency", 25000, encoder) as rig:
        rig.start_rtmp_server()
        probe = LatencyProbe(rig)
        probe.receiver.set_state(Gst.State.PLAYING)
        rig.start_engine()
        rig.wait_streaming("srt")
        probe.sender.set_state(Gst.State.PLAYING)
        rig.wait_live()
        time.sleep(seconds)
        samples = probe.latencies_ms()[1:]
        probe.sender.set_state(Gst.State.NULL)
        rig.stop_engine()
        probe.receiver.set_state(Gst.State.NULL)
    return {"samples": len(samples), "min_ms": min(samples), "median_ms": statistics.median(samples),
            "max_ms": max(samples), "srt_windows_ms": SRT_INPUT_MS + SRT_OUTPUT_MS}


def measure_load(encoder: str, engines: int, seconds: float) -> list[dict[str, float]]:
    """Run `engines` concurrent engines for `seconds` (s) and collect per-engine resource metrics.

    `cpu_cores`, `rss_growth_mb`, `fd_growth`, and `frames_dropped` are deltas over `seconds`;
    `destination_failures` is the cumulative `failures_total` since engine start.
    Blind spot: does not decode or validate SRT/RTMP media content, only engine counters.
    Also reads `rig.processes["engine"].pid`, which is the launcher PID (not the inner engine
    PID) when `BME_ENGINE` wraps a container command (unlike `rig.engine_process()`).
    """
    rigs = [Rig(f"bench_load{n}", 25100 + n * 10, encoder) for n in range(engines)]
    feed = rigs[0].dir / "feed.ts"
    senders: list[subprocess.Popen[bytes]] = []
    try:
        record_feed(feed, seconds + 12)
        for rig in rigs:
            rig.start_rtmp_server()
            rig.start_srt_receiver()
        time.sleep(0.5)
        for rig in rigs:
            rig.start_engine()
        for rig in rigs:
            rig.wait_streaming("srt", "rtmp")
        senders = [replay_feed(feed, rig) for rig in rigs]
        for rig in rigs:
            rig.wait_live(20)
        time.sleep(3)
        pids = [rig.processes["engine"].pid for rig in rigs]
        before = [cpu_seconds(pid) for pid in pids]
        first = [rig.status()["liveness"] for rig in rigs]
        time.sleep(seconds)
        used = [cpu_seconds(pid) - start for pid, start in zip(pids, before)]
        last = [rig.status() for rig in rigs]
        return [{
            "cpu_cores": round(cpu / seconds, 2),
            "rss_mb": round(status["liveness"]["process_rss_bytes"] / 1e6),
            "rss_growth_mb": round((status["liveness"]["process_rss_bytes"] - start["process_rss_bytes"]) / 1e6, 1),
            "fd_growth": status["liveness"]["process_open_fds"] - start["process_open_fds"],
            "frames_dropped": status["liveness"]["ingest_frames_dropped_total"] - start["ingest_frames_dropped_total"],
            "destination_failures": sum(d["failures_total"] for d in status["destinations"]),
        } for cpu, start, status in zip(used, first, last)]
    finally:
        for sender in senders:
            sender.kill()
            sender.wait()
        for rig in rigs:
            rig.__exit__()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--encoder", choices=("x264", "openh264", "nvenc"), default="openh264")
    parser.add_argument("--engines", type=int, default=4)
    parser.add_argument("--seconds", type=float, default=20)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    Gst.init(None)
    version = subprocess.run(["gst-inspect-1.0", "--version"], capture_output=True, text=True, check=True).stdout
    report = {"encoder": args.encoder, "gstreamer": version.splitlines()[0].split()[-1], "cpus": os.cpu_count(),
              "latency": measure_latency(args.encoder, 20),
              "load": measure_load(args.encoder, args.engines, args.seconds)}
    text = json.dumps(report, indent=2)
    print(text)
    if args.json:
        args.json.write_text(text + "\n")
    lost = sum(e["frames_dropped"] + e["destination_failures"] for e in report["load"])
    return 1 if lost else 0


if __name__ == "__main__":
    sys.exit(main())
