#!/usr/bin/env python3
"""Runs engines for hours and checks every second of their SRT output, while things fail around them.

Usage: soak.py --out DIR [--encoder nvenc|x264|openh264] [--seconds S] [--fault-every S]

  steady   nothing fails
  fast     its sender's clock runs 100 ppm fast
  slow     its sender's clock runs 100 ppm slow
  faulty   its input and its RTMP server fail in turn

DIR gets samples.jsonl, events.jsonl, summary.json (rewritten as it goes), and any bad segment.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Final

from rig import PASSPHRASE, CheckFailed, Rig, cut, expected_tracks, run_tool
from run import AAC_FRAME_MS, FRAME_MS, measure_offsets
from transport import analyze_timeline, analyze_transport

# Duration of each raw MPEG-TS SRT capture slice (s).
SEGMENT_S: Final[float] = 60
# Interval between engine status, GPU, and host load snapshots (s).
SAMPLE_S: Final[float] = 30
# Repeated at the start of the next segment, so that no boundary goes unchecked (bytes; ~2.07 s at 8 Mbps).
OVERLAP_BYTES: Final[int] = 188 * 11_000
# Maximum number of failing .ts segments copied to --out as evidence.
MAX_EVIDENCE: Final[int] = 20
# GPU temperature safety cutoff (°C) that stops the soak run early.
MAX_GPU_TEMPERATURE_C: Final[int] = 85
# Nominal input/output progressive frame rate (frames/s) for 1080p59.94.
FRAMES_PER_S: Final[float] = 60_000 / 1001
# Frame lock hysteresis is 0.75 frames (~12.5 ms in crates/engine/src/program/timeline.rs);
# the live test sender is up to 8.2 ms off (docs/measurements.md), summing to 20.7 ms.
MAX_SYNC_ERROR_MS: Final[float] = 21


@dataclass(frozen=True)
class Role:
    """Soak-test station role: optional sender clock error (`clock_ppm`, ppm) and fault injection."""
    name: str
    clock_ppm: int = 0
    is_faulty: bool = False


# The four concurrent stations run in every soak test.
ROLES: Final[tuple[Role, ...]] = (Role("steady"), Role("fast", 100), Role("slow", -100), Role("faulty", is_faulty=True))


class Log:
    """Thread-safe recorder for soak JSONL logs, counters, and collected problem strings."""
    def __init__(self, out: Path) -> None:
        self.out = out
        self.lock = threading.Lock()
        self.problems: list[str] = []
        self.counts: dict[str, int] = {}

    def write(self, name: str, **fields: object) -> None:
        line = json.dumps({"at": round(time.time(), 1), **fields})
        with self.lock, open(self.out / f"{name}.jsonl", "a") as stream:
            stream.write(line + "\n")

    def count(self, what: str, amount: int = 1) -> None:
        with self.lock:
            self.counts[what] = self.counts.get(what, 0) + amount

    def problem(self, text: str) -> None:
        with self.lock:
            self.problems.append(f"{time.strftime('%H:%M:%S')} {text}")
        self.write("events", problem=text)


class Station:
    """One engine with its sender, its destinations, and a receiver that slices the SRT output."""

    def __init__(self, role: Role, port: int, args: argparse.Namespace, log: Log, pool: ThreadPoolExecutor) -> None:
        self.role, self.log, self.pool = role, log, pool
        bframes = 0 if args.encoder == "openh264" else 2
        self.pairs = args.channels // 2
        self.rig = Rig(f"soak_{role.name}", port, args.encoder, bframes=bframes,
                       record_rtmp=False, channels=args.channels)
        self.sender_seconds = args.seconds + 3600
        self.deep_every, self.deep_seconds = args.deep_every, args.deep_seconds
        self.segments = 0
        self.last_fault = 0.0
        self.is_stopping = False

    def start(self) -> None:
        self.rig.start_rtmp_server()
        self.receiver = subprocess.Popen(
            ["gst-launch-1.0", "-q", "srtsrc", f"uri=srt://127.0.0.1:{self.rig.srt_port}?mode=listener",
             f"passphrase={PASSPHRASE}", "latency=120", "!", "fdsink", "fd=1", "sync=false"],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        time.sleep(0.5)
        self.rig.start_engine()
        self.rig.wait_streaming("srt", "rtmp")
        self.start_sender()
        self.rig.wait_live(20)
        threading.Thread(target=self._slice, daemon=True).start()

    def start_sender(self) -> None:
        destination = f"srt://127.0.0.1:{self.rig.in_port}?mode=caller&passphrase={PASSPHRASE}"
        self.rig._spawn("sender", [
            sys.executable, "tests/media/sender.py", "--destination", destination, "--clock-ppm", str(self.role.clock_ppm),
            "--duration", str(self.sender_seconds), "--height", "1080"])

    def _slice(self) -> None:
        assert self.receiver.stdout is not None
        overlap = b""
        while not self.is_stopping:
            index, self.segments = self.segments, self.segments + 1
            path = self.rig.dir / f"segment_{index % 4}.ts"
            started = time.time()
            with open(path, "wb") as segment:
                segment.write(overlap)
                size = len(overlap)
                while time.time() - started < SEGMENT_S:
                    chunk = self.receiver.stdout.read(188 * 700)
                    if not chunk:
                        if not self.is_stopping:
                            self.log.problem(f"{self.role.name}: receiver ended")
                        return
                    segment.write(chunk)
                    size += len(chunk)
            with open(path, "rb") as segment:
                segment.seek(max(0, size - OVERLAP_BYTES))
                overlap = segment.read()
            self.pool.submit(self._check, path, index, started)

    def _check(self, path: Path, index: int, started: float) -> None:
        try:
            failures = self._transport_failures(path)
            was_disturbed = self.last_fault > started - 15
            if index % self.deep_every == 0 and index and not was_disturbed:
                failures += self._content_failures(path, index)
        except (CheckFailed, OSError, subprocess.SubprocessError, ValueError, KeyError) as error:
            failures = [f"check failed to run: {error!r:.300}"]
        self.log.count(f"{self.role.name}_segments")
        if failures:
            self.log.problem(f"{self.role.name} segment {index}: " + "; ".join(failures))
            if self.log.counts.get("evidence", 0) < MAX_EVIDENCE:
                self.log.count("evidence")
                shutil.copy(path, self.log.out / f"{self.role.name}_{index}.ts")

    def _transport_failures(self, path: Path) -> list[str]:
        """Check MPEG-TS continuity, PCR (Program Clock Reference) pacing, and stream DTS steps.

        Proves: zero continuity errors, no PES (Packetized Elementary Stream) arriving behind PCR,
        PCR gap <= 40.5 ms (tighter than checks.py's MAX_PCR_GAP_MS = 100.0 ms) with zero
        regressions, and monotonic video/audio DTS steps within `period_ms + 1 ms`.
        Unit: errors/regressions (count), ms.
        Blind spots: checks only SRT output (RTMP is not recorded); does not decode frames or audio.
        """
        ts = analyze_transport(path)
        failures = [] if ts.continuity_errors == 0 else [f"{ts.continuity_errors} continuity errors"]
        if not ts.timed_pes or ts.late_pes:
            failures.append(f"{ts.late_pes}/{ts.timed_pes} PES behind PCR")
        if ts.max_pcr_gap_ms > 40.5 or ts.pcr_regressions:
            failures.append(f"PCR gap {ts.max_pcr_gap_ms:.1f} ms, {ts.pcr_regressions} regressions")
        periods = {f"a:{track}": AAC_FRAME_MS for track in range(self.pairs)}
        periods["v:0"] = FRAME_MS[False]
        for selector, period_ms in periods.items():
            line = analyze_timeline(path, selector)
            if line.non_monotonic_dts or line.max_gap_ms > period_ms + 1:
                failures.append(f"{selector} step {line.max_gap_ms:.1f} ms, {line.non_monotonic_dts} regressions")
        return failures

    def _content_failures(self, path: Path, index: int) -> list[str]:
        """Decode a `deep_seconds` slice to check A/V sync (position 0) and all channel tones.

        Proves: at least 3 interior marker pairs within ±MAX_SYNC_ERROR_MS (21 ms) and all
        expected stereo AAC pairs pass analyze_channels.py.
        Unit: ms (sync), Hz/dBFS (channels).
        Blind spots: segment 0 is always skipped (`and index` in `_check`), samples only
        `deep_seconds` of one segment every `deep_every` segments, checks A/V sync on audio
        position 0 only, and skips segments overlapping recent faults.
        """
        sample = cut(path, 3, self.deep_seconds, f"deep_{index % 4}.ts")
        # The cut may separate the first or last flash from its beep.
        offsets = measure_offsets(sample)[1:-1]
        self.log.write("sync", station=self.role.name, segment=index, offsets_ms=[round(o, 1) for o in offsets])
        self.log.count(f"{self.role.name}_deep_checks")
        failures = []
        if len(offsets) < 3 or max(abs(o) for o in offsets) > MAX_SYNC_ERROR_MS:
            failures.append(f"sync {offsets}")
        expected = sample.with_suffix(".expected.json")
        expected.write_text(json.dumps(expected_tracks(self.pairs)))
        ok, output = run_tool("analyze_channels.py", str(sample), str(expected))
        return failures if ok else [*failures, f"channels: {output}"]

    def stop(self) -> None:
        self.is_stopping = True
        code = self.rig.stop_engine()
        if code != 0:
            self.log.problem(f"{self.role.name}: engine exit code {code}")
        self.receiver.kill()
        self.receiver.wait()
        self.rig.__exit__()


class Faults:
    """Breaks one station's surroundings in turn; its output must never notice more than the slate."""

    def __init__(self, station: Station, log: Log) -> None:
        self.station, self.log = station, log
        self.actions = [self.replace_sender, self.kill_rtmp, self.freeze_sender, self.freeze_rtmp]
        self.done = 0

    def next(self) -> None:
        action = self.actions[self.done % len(self.actions)]
        self.done += 1
        self.station.last_fault = time.time()
        try:
            action()
        except CheckFailed as error:
            self.log.problem(f"fault {action.__name__}: {error!s:.300}")
        self.station.last_fault = time.time()
        self.log.count(f"fault_{action.__name__}")

    def _recovered(self, name: str, seconds: float) -> None:
        self.log.write("events", fault=name, recovered_s=round(seconds, 2))

    def _wait_slate(self) -> None:
        self.station.rig.wait_for(
            lambda: (self.station.rig.status() or {}).get("liveness", {}).get("contingency_slate_active", False), 10, "slate")

    def replace_sender(self) -> None:
        self.station.rig.signal("sender", signal.SIGKILL)
        self._wait_slate()
        self.station.start_sender()
        self._recovered("replace_sender", self.station.rig.wait_live(20))

    def freeze_sender(self) -> None:
        self.station.rig.signal("sender", signal.SIGSTOP)
        self._wait_slate()
        self.station.rig.signal("sender", signal.SIGKILL)
        self.station.start_sender()
        self._recovered("freeze_sender", self.station.rig.wait_live(20))

    def _wait_rtmp(self, state: str) -> float:
        return self.station.rig.wait_for(
            lambda: self.station.rig.destination("rtmp")["state"]["state"] == state, 30, f"rtmp {state}")

    def kill_rtmp(self) -> None:
        self.station.rig.signal("rtmp_server", signal.SIGKILL)
        self._wait_rtmp("reconnecting")
        self.station.rig.start_rtmp_server()
        self._recovered("kill_rtmp", self._wait_rtmp("streaming"))

    def freeze_rtmp(self) -> None:
        self.station.rig.signal("rtmp_server", signal.SIGSTOP)
        self._wait_rtmp("reconnecting")
        self.station.rig.signal("rtmp_server", signal.SIGCONT)
        self._recovered("freeze_rtmp", self._wait_rtmp("streaming"))


def gpu_sample() -> dict[str, float]:
    """Query one nvidia-smi snapshot (utilization %, memory MiB, temp °C, power W), or `{}`."""
    if not shutil.which("nvidia-smi"):
        return {}
    fields = ("utilization.encoder", "utilization.decoder", "memory.used", "temperature.gpu", "power.draw")
    output = subprocess.run(["nvidia-smi", f"--query-gpu={','.join(fields)}", "--format=csv,noheader,nounits"],
                            capture_output=True, text=True, timeout=20).stdout
    values = output.strip().split(", ")
    return dict(zip(fields, map(float, values))) if len(values) == len(fields) else {}


def take_sample(stations: list[Station], log: Log, started: float) -> dict[str, dict]:
    """Poll `/v1/status` on all stations, append one line to `samples.jsonl`, and return snapshot."""
    sample: dict[str, dict] = {}
    for station in stations:
        status = station.rig.status()
        if status is None:
            log.problem(f"{station.role.name}: engine does not answer")
            continue
        sample[station.role.name] = {
            **{k: status["liveness"][k] for k in (
                "ingest_frames_dropped_total", "ingest_sessions_total", "audio_clipped_samples_total",
                "contingency_slate_active", "process_open_fds", "process_rss_bytes")},
            "failures": {d["id"]: d["failures_total"] for d in status["destinations"]}}
    log.write("samples", elapsed_s=round(time.time() - started), gpu=gpu_sample(),
              load=os.getloadavg()[0], **sample)
    return sample


def judge(first: dict[str, dict], last: dict[str, dict], elapsed_s: float, log: Log) -> dict:
    """Evaluate soak pass/fail from logged problems and counter deltas between `first` and `last`.

    Proves: non-faulty stations had zero destination failures, no input session restarts, and
    dropped frames within `expected_from_clock * 1.2 + 3`; faulty station had zero SRT failures.
    Does not assert `process_rss_bytes`, `process_open_fds`, or `audio_clipped_samples_total`
    (those are recorded in `samples.jsonl` and in `summary.json` under `first`/`last`, not checked).
    """
    problems = list(log.problems)
    for role in ROLES:
        if role.name not in first or role.name not in last:
            problems.append(f"{role.name}: no counters")
            continue
        before, after = first[role.name], last[role.name]
        dropped = after["ingest_frames_dropped_total"] - before["ingest_frames_dropped_total"]
        # A fast sender delivers more frames than the program has room for; that is not a fault.
        expected = max(0, role.clock_ppm) * 1e-6 * FRAMES_PER_S * elapsed_s
        if not role.is_faulty and dropped > expected * 1.2 + 3:
            problems.append(f"{role.name}: {dropped} frames dropped, {expected:.0f} explained by the clock")
        if after["failures"]["srt"] or (after["failures"]["rtmp"] and not role.is_faulty):
            problems.append(f"{role.name}: destination failures {after['failures']}")
        if after["ingest_sessions_total"] != before["ingest_sessions_total"] and not role.is_faulty:
            problems.append(f"{role.name}: input session restarted")
    return {"passed": not problems, "elapsed_s": round(elapsed_s), "problems": problems,
            "counts": log.counts, "first": first, "last": last}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--encoder", choices=("x264", "openh264", "nvenc"), default="nvenc")
    parser.add_argument("--channels", type=int, choices=(8, 16), default=8)
    parser.add_argument("--seconds", type=float, default=300)
    parser.add_argument("--fault-every", type=float, default=600)
    # Sync and channel identity decode the picture and sound, so they are checked less often.
    parser.add_argument("--deep-every", type=int, default=5, help="segments between sync and channel checks")
    parser.add_argument("--deep-seconds", type=float, default=12)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    log = Log(args.out)
    should_stop = threading.Event()
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, lambda *_: should_stop.set())
    pool = ThreadPoolExecutor(3)
    stations = [Station(role, 26000 + n * 10, args, log, pool) for n, role in enumerate(ROLES)]
    faults = Faults(next(s for s in stations if s.role.is_faulty), log)
    summary: dict = {"passed": False, "problems": ["did not start"]}
    try:
        for station in stations:
            station.start()
        time.sleep(10)
        started = time.time()
        first = last = take_sample(stations, log, started)
        next_fault = started + args.fault_every
        while time.time() - started < args.seconds and not should_stop.wait(SAMPLE_S):
            if time.time() >= next_fault:
                next_fault += args.fault_every
                faults.next()
            last = take_sample(stations, log, started)
            summary = judge(first, last, time.time() - started, log)
            (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
            if gpu_sample().get("temperature.gpu", 0) > MAX_GPU_TEMPERATURE_C:
                log.problem("stopped: GPU too hot")
                break
        elapsed = time.time() - started
    finally:
        for station in stations:
            station.stop()
        pool.shutdown(wait=True, cancel_futures=True)
    summary = judge(first, last, elapsed, log)
    (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({k: summary[k] for k in ("passed", "elapsed_s", "problems", "counts")}, indent=2))
    return 0 if summary["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
