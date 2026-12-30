#!/usr/bin/env python3
"""How much one machine carries, with programs, video profiles, and destinations counted apart.

Usage: capacity.py [--seconds 60] [--json FILE] [CASE ...]

A case is PROGRAMS x PROFILES x DESTINATIONS, both per program, optionally with a codec and a preset:
4x3x4, 8x1x2-h265, 8x1x2-h264-p4. Every profile takes one NVENC session, however many destinations share it.

A card at its limit falls behind slowly: eight programs lost nothing for 20 s and hundreds of pictures
after that. Shorter runs than the default say little.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Final

import rig as test_rig
from bench import cpu_seconds, record_feed, replay_feed
from rig import CheckFailed, Rig
from transport import analyze_timeline

# Starting TCP/UDP port allocated in blocks of 10 per concurrent program engine (same base as soak.py).
BASE_PORT: Final[int] = 26000
# Maximum number of destinations per program; pre-populates BME_CAP_0..7 env vars.
MAX_EXTRA: Final[int] = 8
# Until the last engine is live and settled (seconds added to pre-recorded feed duration).
STARTUP_S: Final[float] = 45
# Nominal frame period (ms) for 59.94 fps progressive video.
FRAME_MS: Final[float] = 1001 / 60
# ABR encoding ladder (resolution, CBR bitrate in kbps) sliced by `case.profiles`.
LADDER: Final[tuple[tuple[str, int], ...]] = (("1920x1080", 6000), ("1280x720", 3000), ("854x480", 1200))
# Default capacity sweep cases run when no positional CLI arguments are given.
CASES: Final[tuple[str, ...]] = ("1x1x2", "4x1x2", "6x1x2", "7x1x2", "8x1x2", "8x1x2-h264-p4", "4x1x8", "8x1x4-h264-p4",
                                 "4x2x2", "4x3x3", "6x2x2-h264-p4", "8x1x2-h265", "8x1x2-av1")
# nvidia-smi CSV query columns sampled once per second (sessions, %, %, %, MiB, W).
GPU_FIELDS: Final[str] = "encoder.stats.sessionCount,utilization.encoder,utilization.decoder,utilization.gpu,memory.used,power.draw"


@dataclass(frozen=True)
class Case:
    """Capacity test shape: concurrent `programs`, video `profiles` and `destinations` per program.

    `codec` defaults to `"h264"`; `preset` is the NVENC speed/quality preset (defaults to `"p5"`).
    """
    programs: int
    profiles: int
    destinations: int
    codec: str
    preset: str

    @classmethod
    def parse(cls, text: str) -> "Case":
        """Parse a case string like `8x1x2`, `8x1x2-h265`, or `8x1x2-h264-p4`."""
        shape, *options = text.split("-")
        programs, profiles, destinations = (int(part) for part in shape.split("x"))
        codec, preset = [*options, *("h264", "p5")[len(options):]]
        return cls(programs, profiles, destinations, codec, preset)


def profile_yaml(name: str, case: Case, size: str, kbps: int) -> str:
    """Format one NVENC CBR (constant bitrate) YAML video profile with 1 s VBV buffer and 2 s GOP."""
    return (f"\n  {name}: {{ codec: {case.codec}, encoder: nvenc, resolution: {size}, fps: 60000/1001, interlaced: preserve, "
            f"rate_control: cbr, bitrate_kbps: {kbps}, vbv_buffer_ms: 1000, gop_frames: 120, "
            f"preset: {case.preset}, tune: hq, bframes: 2 }}")


def write_config(rig: Rig, case: Case) -> None:
    """MPEG-TS cannot carry AV1, so every destination of these programs is RTMP except the first, in H.264 and H.265."""
    sizes = LADDER[:case.profiles]
    profiles = "".join(profile_yaml(f"p{n}", case, size, kbps) for n, (size, kbps) in enumerate(sizes))
    protocol = "rtmp" if case.codec == "h264" else "ertmp"
    track = "tracks: [ { name: mix, codec: aac, bitrate_kbps: 192, L: [ { channel: 1, gain_db: 0 } ], R: [ { channel: 2, gain_db: 0 } ] } ]"
    first = 0 if case.codec == "av1" else 1
    outputs = [] if first == 0 else [
        "  - { id: srt, protocol: srt, url_env: SRT_URL, passphrase_env: SRT_PASS, video_profile: p0, audio_format: aac-4x2 }"]
    outputs += [f"  - {{ id: d{n}, protocol: {protocol}, url_env: BME_CAP_{n}, key_env: RTMP_KEY, video_profile: p{n % case.profiles}, {track} }}"
                for n in range(first, case.destinations)]
    base = rig.config.read_text().split("video_profiles:")[0]
    rig.config.write_text(f"{base}video_profiles:{profiles}\ndestinations:\n" + "\n".join(outputs) + "\n")
    for n in range(MAX_EXTRA):
        os.environ[f"BME_CAP_{n}"] = f"rtmp://127.0.0.1:{rig.rtmp_port}/out{n}"


def allow_extra_addresses() -> None:
    """Pass BME_CAP_0..7 through to the container when `test_rig.ENGINE_COMMAND` runs Docker."""
    command = test_rig.ENGINE_COMMAND
    if command[0] == "docker":
        options = [part for n in range(MAX_EXTRA) for part in ("-e", f"BME_CAP_{n}")]
        command[2:2] = options


def gpu_sample() -> list[float]:
    """Query one snapshot of GPU metrics via nvidia-smi (assumes a single GPU line)."""
    line = subprocess.run(["nvidia-smi", f"--query-gpu={GPU_FIELDS}", "--format=csv,noheader,nounits"],
                          capture_output=True, text=True, check=True, timeout=10).stdout
    return [float(value) for value in line.split(",")]


def machine_cpu() -> tuple[int, int]:
    """Return `(total_jiffies, idle_plus_iowait_jiffies)` from the aggregate `/proc/stat` line."""
    fields = [int(value) for value in Path("/proc/stat").read_text().splitlines()[0].split()[1:]]
    return sum(fields), fields[3] + fields[4]


def measure(rigs: list[Rig], case: Case, feed: Path, seconds: float) -> dict[str, object]:
    """Run all engines in `rigs` together for `seconds` (s) and return GPU, CPU, and health stats.

    `dropped_by_program` and `frames_dropped` are deltas over `seconds`; `failures` is cumulative.
    Blind spots: for AV1, no MPEG-TS capture is recorded so `longest_step_ms` is 0 and only
    engine counters are checked. For H.264/H.265, only `v:0` of the single SRT capture per
    program is timeline-checked; RTMP outputs and audio tracks are not decoded or inspected.
    """
    captures = []
    for rig in rigs:
        rig.start_rtmp_server()
        if case.codec != "av1":
            captures.append(rig.start_srt_receiver())
    time.sleep(0.5)
    for rig in rigs:
        write_config(rig, case)
        rig.start_engine()
    senders = [replay_feed(feed, rig) for rig in rigs]
    try:
        for rig in rigs:
            rig.wait_live(25)
        time.sleep(4)
        pids = [rig.engine_process() for rig in rigs]
        before, cpu_before = [cpu_seconds(pid) for pid in pids], machine_cpu()
        first, started, samples = [rig.status() for rig in rigs], time.monotonic(), []
        while time.monotonic() - started < seconds:
            samples.append(gpu_sample())
            time.sleep(1)
        elapsed = time.monotonic() - started
        engines = [(cpu_seconds(pid) - start) / elapsed for pid, start in zip(pids, before)]
        total, idle = (now - then for now, then in zip(machine_cpu(), cpu_before))
        last = [rig.status() for rig in rigs]
    finally:
        for rig in rigs:
            rig.stop_engine()
        for sender in senders:
            sender.kill()
            sender.wait()
    lines = [analyze_timeline(capture, "v:0") for capture in captures]
    mean = [sum(column) / len(column) for column in zip(*samples)]
    return {
        "nvenc_sessions": int(max(sample[0] for sample in samples)), "encoder_pct": round(mean[1]), "encoder_pct_max": max(s[1] for s in samples),
        "decoder_pct": round(mean[2]), "gpu_pct": round(mean[3]), "gpu_memory_mb": round(mean[4]), "watts": round(mean[5]),
        "machine_cpu_pct": round(100 * (1 - idle / total)), "cores_per_engine": round(sum(engines) / len(engines), 2),
        "rss_mb_max": round(max(status["liveness"]["process_rss_bytes"] for status in last) / 1e6),
        "dropped_by_program": [new["liveness"]["ingest_frames_dropped_total"] - old["liveness"]["ingest_frames_dropped_total"]
                               for new, old in zip(last, first)],
        "frames_dropped": sum(new["liveness"]["ingest_frames_dropped_total"] - old["liveness"]["ingest_frames_dropped_total"]
                              for new, old in zip(last, first)),
        "failures": sum(d["failures_total"] for status in last for d in status["destinations"]),
        "streaming": sum(d["state"]["state"] == "streaming" for status in last for d in status["destinations"]),
        "longest_step_ms": round(max((line.max_gap_ms for line in lines), default=0), 2),
        "alarms": sorted({alarm["code"] for status in last for alarm in status.get("alarms", [])}),
    }


def is_clean(case: Case, result: dict) -> bool:
    """Return True if the capacity case sustained real time with zero drops or failures.

    Proves: no dropped frames, no destination failures, all destinations streaming, no alarms
    other than `input_sync`, and video DTS step <= FRAME_MS + 1 ms (where captured).
    Unit: frames, count, and ms; tolerance: +1 ms on video DTS step.
    Blind spots: `input_sync` alarms are ignored, and for AV1 no MPEG-TS capture is recorded
    so `longest_step_ms` is always 0 and only engine counters are checked.
    """
    # FFmpeg sends the feed in uneven steps, and the engine says so.
    alarms = set(result["alarms"]) - {"input_sync"}
    return (result["frames_dropped"] == result["failures"] == 0 and result["streaming"] == case.programs * case.destinations
            and result["longest_step_ms"] <= FRAME_MS + 1 and not alarms)


def run_case(name: str, seconds: float) -> dict[str, object]:
    """Build (or reuse) the pre-recorded feed, run one capacity case, and clean up all processes."""
    case = Case.parse(name)
    rigs = [Rig(f"capacity{n}", BASE_PORT + 10 * n, "nvenc", record_rtmp=False, keeps_state=True) for n in range(case.programs)]
    feed = rigs[0].dir.parent / f"capacity-feed-{seconds:.0f}.ts"
    if not feed.exists():
        record_feed(feed, seconds + STARTUP_S)
    try:
        result = measure(rigs, case, feed, seconds)
    except (CheckFailed, OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError) as error:
        return {"case": name, "clean": False, "error": repr(error)[:300]}
    finally:
        for rig in rigs:
            rig.__exit__()
    return {"case": name, "clean": is_clean(case, result), **result}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cases", nargs="*", default=CASES)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    allow_extra_addresses()
    results = []
    for name in args.cases:
        results.append(run_case(name, args.seconds))
        print(json.dumps(results[-1]), flush=True)
    if args.json:
        args.json.write_text(json.dumps(results, indent=2) + "\n")
    return 0 if all(result["clean"] for result in results) else 1


if __name__ == "__main__":
    sys.exit(main())
