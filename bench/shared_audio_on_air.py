#!/usr/bin/env python3
"""Split and join shared AAC encodes on air, and lose a receiver meanwhile.

Four SRT destinations start with the same mix, so one encoder serves each pair of channels for
all of them. The test changes the left gain of the first track of `d1` several times and kills the
receiver of `d2`. Every recording must keep its AAC timeline without a gap, and the right side of
`d1`, which nobody touched, must stay equal to that of `d0` but for coding noise.
"""
from __future__ import annotations

import argparse
import array
import json
import math
import os
import signal
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import fanout_cost

CHANGES = [(2.0, -12.0), (5.0, 0.0), (8.0, -6.0), (8.2, 0.0), (11.0, -20.0), (13.0, 0.0)]


def receiver(port: int, path: Path) -> subprocess.Popen:
    return subprocess.Popen(
        ["gst-launch-1.0", "-q", "-e", "srtsrc", f"uri=srt://127.0.0.1:{port}?mode=listener&latency=120", "!",
         "filesink", f"location={path}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def audio_stamps(path: Path, stream: int) -> list[int]:
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", f"a:{stream}", "-show_entries", "packet=pts",
                          "-of", "csv=p=0", str(path)], capture_output=True, text=True, check=True).stdout
    return [int(line.strip(",")) for line in out.split() if line.strip(",").isdigit()]


def sound(path: Path, first_pts: int, seconds: float) -> array.array:
    """Left and right of the first track, from one exact time stamp on."""
    start = first_pts / 90_000
    raw = subprocess.run(["ffmpeg", "-v", "error", "-copyts", "-i", str(path), "-map", "0:a:0", "-af",
                          f"atrim=start={start:.6f}:duration={seconds}", "-f", "f32le", "-ac", "2", "-"],
                         capture_output=True, check=True).stdout
    samples = array.array("f")
    samples.frombytes(raw[: len(raw) // 8 * 8])
    return samples


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--engine", default="target/release/bme-engine")
    parser.add_argument("--out", type=Path, default=Path("out/shared-audio"))
    parser.add_argument("--port", type=int, default=23000)
    options = parser.parse_args()
    options.out.mkdir(parents=True, exist_ok=True)
    feed = options.out / "feed-1080.ts"
    fanout_cost.make_feed(feed, 60, 1080)
    shape = argparse.Namespace(mix="same", pairs=8, codec="h264", height=1080, video_kbps=6000, protocol="srt")
    config = options.out / "program.json"
    config.write_text(json.dumps(fanout_cost.program(shape, 4)))
    api = f"http://127.0.0.1:{options.port + 1}"
    env = dict(os.environ, COST_IN=str(options.port))
    files = [options.out / f"d{n}.ts" for n in range(4)]
    receivers = []
    for n, path in enumerate(files):
        env[f"COST_OUT_{n}"] = f"srt://127.0.0.1:{options.port + 10 + n}?mode=caller&latency=120"
        receivers.append(receiver(options.port + 10 + n, path))
    others: list[subprocess.Popen] = []

    def command(body: dict) -> None:
        request = urllib.request.Request(f"{api}/v1/command", json.dumps(body).encode(),
                                         {"Content-Type": "application/json"}, method="POST")
        urllib.request.urlopen(request, timeout=4).read()

    def counters() -> dict[str, tuple[int, int]]:
        with urllib.request.urlopen(f"{api}/v1/status", timeout=4) as answer:
            destinations = json.load(answer)["destinations"]
        return {d["id"]: (d["failures_total"], d["dropped_units_total"]) for d in destinations}

    try:
        with open(options.out / "engine.log", "w") as log:
            others.append(subprocess.Popen([options.engine, "run", str(config), "--api-bind", api[7:]], env=env,
                                           stdout=log, stderr=log))
            time.sleep(1.5)
            others.append(subprocess.Popen(
                ["ffmpeg", "-v", "error", "-re", "-i", str(feed), "-map", "0", "-c", "copy", "-f", "mpegts",
                 f"srt://127.0.0.1:{options.port}?mode=caller&latency=120000"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            time.sleep(8)
            before = counters()
            started = time.monotonic()
            is_lost = False
            for at, gain_db in CHANGES:
                time.sleep(max(0.0, at - (time.monotonic() - started)))
                command({"command": "set_gain", "update": {
                    "destination_id": "d1", "track": 0, "input_channel": 1, "output_channel": 1,
                    "gain_db": gain_db, "muted": False, "ramp_ms": 50}})
                if not is_lost:
                    receivers[2].kill()
                    is_lost = True
            time.sleep(3)
            after = counters()
    finally:
        for child in reversed(others):
            child.send_signal(signal.SIGTERM)
            child.wait(12)
        for child in receivers:
            if child.poll() is None:
                child.send_signal(signal.SIGINT)
            child.wait(10)

    failures = {key: (after[key][0] - before[key][0], after[key][1] - before[key][1]) for key in after}
    print("failures and dropped units per destination, from the first change on:", failures)
    is_good = all(failures[f"d{n}"] == (0, 0) or n == 2 for n in range(4)) and failures["d2"][0] > 0
    for n in (0, 1, 3):
        for stream in range(8):
            stamps = audio_stamps(files[n], stream)
            steps = {b - a for a, b in zip(stamps, stamps[1:])}
            # One AAC frame is 1920 ticks of 90 kHz. Nanosecond rounding can move one by a tick.
            is_even = bool(stamps) and steps <= {1919, 1920, 1921}
            is_good &= is_even
            if stream == 0 or not is_even:
                print(f"d{n} track {stream}: {len(stamps)} units, steps {sorted(steps)}")
    first = max(audio_stamps(files[n], 0)[20] for n in (0, 1))
    a, b = (sound(files[n], first, 25.0) for n in (0, 1))
    frames = min(len(a), len(b)) // 2
    block, worst, levels = 512, [], []
    for at in range(0, frames - block, block):
        level = sum(a[2 * i + 1] ** 2 for i in range(at, at + block)) + 1e-12
        if level < block * 1e-5:
            continue  # the silence before the sender and after it
        apart = sum((a[2 * i + 1] - b[2 * i + 1]) ** 2 for i in range(at, at + block)) + 1e-12
        worst.append((10 * math.log10(apart / level), at / 48_000))
        left = [sum(s[2 * i] ** 2 for i in range(at, at + block)) + 1e-12 for s in (a, b)]
        levels.append(10 * math.log10(left[1] / left[0]))
    worst.sort(reverse=True)
    print("untouched side, d1 against d0, worst blocks (dB, second):", [(round(d, 1), round(t, 2)) for d, t in worst[:5]])
    is_equal = sum(d < -100 for d, _ in worst)
    print(f"blocks that are bit for bit equal: {is_equal} of {len(worst)}")
    print(f"touched side, d1 against d0: from {min(levels):.1f} to {max(levels):.1f} dB")
    is_good &= worst[0][0] < -20 and is_equal > 0 and min(levels) < -18
    print("passed" if is_good else "FAILED")
    return 0 if is_good else 1


if __name__ == "__main__":
    sys.exit(main())
