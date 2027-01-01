#!/usr/bin/env python3
"""CPU cost of one program, thread by thread, as destinations are added.

Starts the real engine with a recorded 16-channel feed over SRT, one receiver per
destination, and adds up the CPU time of every engine thread over a fixed window.
Needs only the Python standard library, FFmpeg and the GStreamer tools.

CPU seconds depend on the clock speed that the governor picks. `user Mcycles/s` comes
from the hardware counters (perf_event_open, user space only) and does not.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import os
import re
import signal
import statistics
import struct
import subprocess
import sys
import time
import urllib.request
from collections import defaultdict
from pathlib import Path

LIBC = ctypes.CDLL(None, use_errno=True)
PERF_EVENT_OPEN = 298  # x86-64
CYCLES, INSTRUCTIONS = 0, 1


def open_counter(tid: int, event: int) -> int | None:
    """Count one hardware event of one thread, outside the kernel."""
    disabled, exclude_kernel, exclude_hv = 0, 1 << 5, 1 << 6
    attr = struct.pack("IIQQQQQ", 0, 112, event, 0, 0, 0, disabled | exclude_kernel | exclude_hv)
    attr = attr.ljust(112, b"\0")
    fd = LIBC.syscall(PERF_EVENT_OPEN, attr, tid, -1, -1, 0)
    return fd if fd >= 0 else None


def make_feed(path: Path, seconds: int, height: int) -> None:
    """Moving picture and eight stereo tracks of tones over noise. Silence would flatter the AAC encoder."""
    if path.exists():
        return
    inputs = ["-f", "lavfi", "-i", f"testsrc2=size={height * 16 // 9}x{height}:rate=60000/1001"]
    maps = ["-map", "0:v"]
    for track in range(8):
        left, right = 220 + 90 * track, 275 + 110 * track
        sound = (
            f"aevalsrc='0.15*sin(2*PI*{left}*t)*(1+0.5*sin(2*PI*3*t))+0.1*sin(2*PI*{left * 7}*t)"
            f"|0.15*sin(2*PI*{right}*t)+0.1*sin(2*PI*{right * 5}*t)*(1+0.5*sin(2*PI*2*t))':s=48000[t];"
            f"anoisesrc=color=pink:amplitude=0.15:seed={track}:r=48000,aformat=channel_layouts=stereo[n];"
            "[t][n]amix=inputs=2:normalize=0"
        )
        inputs += ["-f", "lavfi", "-i", sound]
        maps += ["-map", f"{track + 1}:a"]
    subprocess.run(
        ["ffmpeg", "-v", "error", "-y", *inputs, *maps, "-t", str(seconds), "-c:v", "h264_nvenc", "-b:v", "8M",
         "-g", "60", "-bf", "0", "-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709",
         "-color_trc", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "192k", "-f", "mpegts", str(path)],
        check=True,
    )


def program(args: argparse.Namespace, destinations: int) -> dict:
    def contribution(channel: int, gain_db: float) -> dict:
        return {"channel": channel, "gain_db": gain_db}

    def tracks(destination: int) -> list[dict]:
        # Different mixes: every destination is 0.1 dB away from the one before it.
        gain = -0.1 * destination if args.mix == "different" else 0.0
        return [
            {"name": f"t{pair}", "codec": "aac", "bitrate_kbps": 192,
             "L": [contribution(2 * pair + 1, gain)], "R": [contribution(2 * pair + 2, gain)]}
            for pair in range(args.pairs)
        ]

    profile = {
        "codec": args.codec, "encoder": "nvenc", "resolution": f"{args.height * 16 // 9}x{args.height}",
        "fps": "60000/1001", "interlaced": "preserve", "rate_control": "cbr", "bitrate_kbps": args.video_kbps,
        "gop_frames": 120, "preset": "p4", "tune": "hq", "bframes": 2 if args.codec == "h264" else 0,
    }
    return {
        "config_version": 1,
        "program": {"id": "pgm1", "name": "cost"},
        "input": {
            "type": "srt", "mode": "listener", "port_env": "COST_IN", "latency_ms": 120,
            "video": {"format": f"{args.height}p5994", "color": "bt709-limited"},
            "audio_map": [{"track": c // 2, "channel": c % 2, "to": c + 1} for c in range(16)],
        },
        "channels": {str(c): f"c{c}" for c in range(1, 17)},
        "contingency": {"failover_confirm_ms": 1000, "recovery_confirm_ms": 1000, "recovery": "automatic"},
        "video_profiles": {"v": profile},
        "destinations": [
            {"id": f"d{n}", "protocol": args.protocol, "url_env": f"COST_OUT_{n}", "video_profile": "v",
             "tracks": tracks(n)}
            for n in range(destinations)
        ],
    }


def thread_group(name: str, encodes: int) -> str:
    """GStreamer names a streaming thread after the element and pad that own it, cut at 15 characters.

    Engines without names for these sources number them in order of creation: the picture, one per
    AAC encode, one per input track, and then those of the destinations.
    """
    source = re.match(r"appsrc(\d+):", name)
    if source:
        number = int(source[1])
        if number == 0:
            return "in: video appsrc"
        if number <= encodes:
            return "AAC encode"
        return "in: audio appsrc" if number <= encodes + 8 else "dest: appsrc+parse"
    if re.match(r"aac\d+:", name):
        return "AAC encode"
    return re.sub(r"\d+", "N", name)


class Threads:
    def __init__(self, pid: int) -> None:
        self.pid = pid
        self.counters: dict[int, list[int | None]] = {}

    def read(self) -> dict[int, tuple[str, int, int, int, int]]:
        found = {}
        for task in Path(f"/proc/{self.pid}/task").iterdir():
            tid = int(task.name)
            try:
                name = (task / "comm").read_text().strip()
                run_ns = int((task / "schedstat").read_text().split()[0])
                switches = sum(int(n) for n in re.findall(r"ctxt_switches:\s+(\d+)", (task / "status").read_text()))
            except (FileNotFoundError, ProcessLookupError):
                continue
            if tid not in self.counters:
                self.counters[tid] = [open_counter(tid, event) for event in (CYCLES, INSTRUCTIONS)]
            values = [int.from_bytes(os.read(fd, 8), "little") if fd else 0 for fd in self.counters[tid]]
            found[tid] = (name, run_ns, switches, *values)
        return found


def measure(pid: int, seconds: float, encodes: int) -> dict:
    threads = Threads(pid)
    before, started = threads.read(), time.monotonic()
    time.sleep(seconds)
    after, elapsed = threads.read(), time.monotonic() - started
    groups: dict[str, list[float]] = defaultdict(lambda: [0, 0.0, 0.0, 0.0, 0.0])
    for tid, (name, *values) in after.items():
        previous = before.get(tid, (name, 0, 0, 0, 0))[1:]
        group = groups[thread_group(name, encodes)]
        group[0] += 1
        for index, (now, then) in enumerate(zip(values, previous)):
            group[index + 1] += (now - then) / elapsed
    return {
        name: {"threads": n, "cpu_pct": run / 1e7, "switches_s": switches, "user_mcycles_s": cycles / 1e6,
               "user_minstr_s": instructions / 1e6}
        for name, (n, run, switches, cycles, instructions) in groups.items()
    }


def encodes_of(args: argparse.Namespace, destinations: int) -> int:
    return 0 if args.named_sources else destinations * args.pairs


def run(args: argparse.Namespace, destinations: int, work: Path) -> dict:
    config = work / "program.json"
    config.write_text(json.dumps(program(args, destinations)))
    env = dict(os.environ, COST_IN=str(args.port))
    children: list[subprocess.Popen] = []
    api = args.port + 1
    try:
        if args.protocol == "srt":
            receivers: list[str] = []
            for n in range(destinations):
                port = args.port + 10 + n
                env[f"COST_OUT_{n}"] = f"srt://127.0.0.1:{port}?mode=caller&latency=120"
                receivers += [f"srtsrc uri=srt://127.0.0.1:{port}?mode=listener&latency=120 !",
                              "filesink" if args.record and n < args.record else "fakesink"]
                if args.record and n < args.record:
                    receivers += [f"location={work}/d{n}.ts"]
            command = ["gst-launch-1.0", "-q", *" ".join(receivers).split()]
            children.append(subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        else:
            for n in range(destinations):
                env[f"COST_OUT_{n}"] = f"{args.rtmp_server}/d{n}"
        log = open(work / "engine.log", "w")
        engine = subprocess.Popen([args.engine, "run", str(config), "--api-bind", f"127.0.0.1:{api}"],
                                  env=env, stdout=log, stderr=log)
        children.append(engine)
        time.sleep(1.5)
        children.append(subprocess.Popen(
            ["ffmpeg", "-v", "error", "-re", "-stream_loop", "-1", "-i", str(args.feed), "-map", "0", "-c", "copy",
             "-f", "mpegts", f"srt://127.0.0.1:{args.port}?mode=caller&latency=120000"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        time.sleep(args.settle)

        def status() -> dict:
            with urllib.request.urlopen(f"http://127.0.0.1:{api}/v1/status", timeout=4) as answer:
                return json.load(answer)

        first = status()
        groups = measure(engine.pid, args.seconds, encodes_of(args, destinations))
        last = status()
        streaming = sum(d["state"]["state"] == "streaming" if isinstance(d["state"], dict) else d["state"] == "streaming"
                        for d in last["destinations"])
        live = last["liveness"]
        assert not live["contingency_slate_active"] and not live["contingency_freeze_active"], "not live"
        return {
            "destinations": destinations, "streaming": streaming, "groups": groups,
            "cpu_pct": sum(g["cpu_pct"] for g in groups.values()),
            "user_mcycles_s": sum(g["user_mcycles_s"] for g in groups.values()),
            "switches_s": sum(g["switches_s"] for g in groups.values()),
            "threads": sum(g["threads"] for g in groups.values()),
            "rss_mb": live["process_rss_bytes"] / 1e6,
            "dropped": {key: live[key] - first["liveness"][key] for key in
                        ("ingest_frames_dropped_total", "audio_encoder_drops_total", "ingest_audio_late_total")},
            "units_dropped": sum(d["dropped_units_total"] for d in last["destinations"])
            - sum(d["dropped_units_total"] for d in first["destinations"]),
        }
    finally:
        for child in reversed(children):
            child.send_signal(signal.SIGTERM)
        for child in children:
            try:
                child.wait(10)
            except subprocess.TimeoutExpired:
                child.kill()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--engine", default="target/release/bme-engine")
    parser.add_argument("--destinations", type=int, nargs="+", default=[1, 4, 8, 32])
    parser.add_argument("--pairs", type=int, default=8, help="stereo tracks per destination (RTMP takes 1)")
    parser.add_argument("--mix", choices=("same", "different"), default="same")
    parser.add_argument("--protocol", choices=("srt", "rtmp", "ertmp"), default="srt")
    parser.add_argument("--rtmp-server", default="rtmp://127.0.0.1:1935")
    parser.add_argument("--codec", choices=("h264", "h265"), default="h264")
    parser.add_argument("--height", type=int, default=1080)
    parser.add_argument("--video-kbps", type=int, default=6000)
    parser.add_argument("--seconds", type=float, default=15)
    parser.add_argument("--settle", type=float, default=9)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--port", type=int, default=21000)
    parser.add_argument("--record", type=int, default=0, help="keep the output of the first N SRT destinations")
    parser.add_argument("--named-sources", action="store_true", help="the engine names its AAC sources `aacN`")
    parser.add_argument("--out", type=Path, default=Path("out/fanout-cost"))
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    args.feed = args.out / f"feed-{args.height}.ts"
    make_feed(args.feed, 60, args.height)
    for destinations in args.destinations:
        runs = [run(args, destinations, args.out) for _ in range(args.repeat)]
        runs.sort(key=lambda r: r["cpu_pct"])
        middle = runs[len(runs) // 2]
        spread = [round(r["cpu_pct"], 1) for r in runs]
        print(f"\n## {destinations} destinations, {args.mix} mix, {args.pairs} pairs, {args.protocol} {args.codec}: "
              f"CPU {middle['cpu_pct']:.1f}% of a core (runs {spread}), "
              f"user {statistics.median(r['user_mcycles_s'] for r in runs):.0f} Mcycles/s, "
              f"{middle['switches_s']:.0f} switches/s, {middle['threads']} threads, {middle['rss_mb']:.0f} MB, "
              f"streaming {[r['streaming'] for r in runs]}, dropped {middle['dropped']} {middle['units_dropped']}")
        ranked = sorted(middle["groups"].items(), key=lambda item: -item[1]["cpu_pct"])
        for name, group in ranked[:args_rows(ranked)]:
            print(f"  {name:<18} x{group['threads']:<4} {group['cpu_pct']:7.2f}%  {group['user_mcycles_s']:8.1f} Mcyc/s"
                  f"  {group['user_minstr_s']:8.1f} Minstr/s  {group['switches_s']:8.0f} sw/s")
        with open(args.out / "results.jsonl", "a") as results:
            for result in runs:
                results.write(json.dumps({"engine": args.engine, "mix": args.mix, "pairs": args.pairs,
                                          "protocol": args.protocol, "codec": args.codec, **result}) + "\n")
        sys.stdout.flush()
    return 0


def args_rows(ranked: list) -> int:
    return sum(1 for _, group in ranked if group["cpu_pct"] >= 0.15)


if __name__ == "__main__":
    sys.exit(main())
