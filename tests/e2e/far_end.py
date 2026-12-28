#!/usr/bin/env python3
"""The other end of the network: sends to five engines on another machine and checks what comes back.

Usage, first on the machine with the GPU, then on this one:
  far_end.py write --far THIS_HOST --out DIR     (one directory per engine: program.yaml and env; and secrets.json)
  far_end.py watch --engine ENGINE_ADDRESS --secrets secrets.json --sources DIR --out DIR [--seconds S]

Every `write` makes new secrets. Copy secrets.json to this machine: both ends listen on the network.

Every minute of each output is checked for gaps, codec, and raster; every second one also for sync and
the place of each channel. Meanwhile program 1 loses its sender or its receiver, or gets a stalled sender, every ten minutes, and
program 5 gets an uneven sender. The others must not notice.
DIR gets events.jsonl, samples.jsonl, summary.json (rewritten as it goes), and any bad minute.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import secrets
import shutil
import signal
import subprocess
import sys
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass
from fractions import Fraction
from pathlib import Path
from typing import Final

import numpy as np

from combinations import (FORMATS, SAMPLE_RATE, SHUFFLED, SHUFFLED_STEREO, Case, case_yaml, check_channels, check_delay, check_picture,
                          decode_channels, picture_filter, picture_input)
from rig import CheckFailed, expected_mix, expected_positions
from run import Report, measure_offsets, position_mapping
from transport import analyze_transport

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "media"))
from channels import CHANNEL_FREQUENCIES_HZ, TONE_VOLUME_LINEAR  # noqa: E402

PROGRAMS: Final[tuple[Case, ...]] = (
    Case("bunny", "1080p5994", 8, "straight", (0, 0), ("h264", "h264"), 2, "native", "off", "freeze"),
    Case("match", "1080i5994", 16, "shuffled", (0, 200), ("h265", "av1"), 2, "native", "on"),
    Case("bunny", "1080i50", 16, "straight", (300, 0), ("h264", "av1"), 0, "to720"),
    Case("match", "720p5994", 8, "shuffled", (0, 3000), ("h265", "h264"), 2, "native", "on"),
    Case("bunny", "1080p5994", 8, "straight", (0, 0), ("h264", "h265"), 2, "native", "on", "freeze"),
)
FAULTY: Final[str] = "program1"
UNEVEN: Final[str] = "program5"
FAULT_EVERY_S: Final[float] = 600
RECOVERY_S: Final[float] = 30
REROUTE_EVERY_S: Final[float] = 150
# From the command to the last sound in the old order: latency plus the longest delay.
REROUTE_MARGIN_S: Final[float] = 7
DEEP_EVERY: Final[int] = 2
# Worth keeping the recording, although it is within the tolerance.
UNSTEADY_MS: Final[float] = 5
MAX_MEMORY_GROWTH_BYTES: Final[int] = 80_000_000
FIRST_PORT: Final[int] = 24000
RTMP_PORT: Final[int] = 1935
SEGMENT_S: Final[float] = 60
SAMPLE_S: Final[float] = 15
MAX_EVIDENCE: Final[int] = 20


@dataclass(frozen=True)
class Secrets:
    passphrase: str
    stream_key: str
    token: str

    @staticmethod
    def new() -> Secrets:
        return Secrets(*(secrets.token_hex(16) for _ in range(3)))


def write_private(path: Path, text: str) -> None:
    path.touch(mode=0o600)
    path.chmod(0o600)
    path.write_text(text)


def ports(index: int) -> tuple[int, int, int]:
    """Engine input, engine API, and SRT output."""
    first = FIRST_PORT + 10 * index
    return first, first + 1, first + 2


def write(args: argparse.Namespace) -> None:
    keys = Secrets.new()
    args.out.mkdir(parents=True, exist_ok=True)
    write_private(args.out / "secrets.json", json.dumps(asdict(keys)))
    for index, case in enumerate(PROGRAMS):
        folder = args.out / f"program{index + 1}"
        folder.mkdir(parents=True, exist_ok=True)
        input_port, api_port, output_port = ports(index)
        (folder / "program.yaml").write_text(case_yaml(case).replace("id: pgm1", f"id: pgm{index + 1}"))
        environment = {
            "IN_PORT": input_port, "IN_PASS": keys.passphrase, "SRT_PASS": keys.passphrase, "RTMP_KEY": keys.stream_key,
            "BME_API_TOKEN": keys.token,
            "SRT_URL": f"srt://{args.far}:{output_port}?mode=caller&latency=200",
            "RTMP_URL": f"rtmp://{args.far}:{RTMP_PORT}/program{index + 1}", "BME_API_BIND": f"0.0.0.0:{api_port}",
        }
        write_private(folder / "env", "".join(f"{name}={value}\n" for name, value in environment.items()))


class Log:
    def __init__(self, out: Path) -> None:
        self.out, self.lock = out, threading.Lock()
        self.problems: list[str] = []
        self.counts: dict[str, int] = {}

    def write(self, name: str, **fields: object) -> None:
        with self.lock, open(self.out / f"{name}.jsonl", "a") as stream:
            stream.write(json.dumps({"at": round(time.time(), 1), **fields}) + "\n")

    def count(self, what: str) -> int:
        with self.lock:
            self.counts[what] = self.counts.get(what, 0) + 1
            return self.counts[what]

    def problem(self, text: str) -> None:
        with self.lock:
            self.problems.append(f"{time.strftime('%H:%M:%S')} {text}")
        self.write("events", problem=text)


def is_on_air(liveness: dict) -> bool:
    return not (liveness["contingency_slate_active"] or liveness.get("contingency_freeze_active"))


def marker_period(case: Case) -> Fraction:
    """One flash and one beep per whole number of pictures: exact however long the test."""
    pictures = FORMATS[case.format] / (2 if case.interlaced else 1)
    return round(pictures) / pictures


def signal_command(case: Case, sources: Path) -> list[str]:
    picture, video = picture_input(case.picture, sources)
    if picture == "pattern":
        raise SystemExit(f"no {case.picture} footage in {sources}")
    rate = FORMATS[case.format]
    pictures = rate / 2 if case.interlaced else rate
    every = round(pictures)
    graph = picture_filter(picture, case)
    flash = f"drawbox=color=white:t=fill:enable='eq(mod(n,{every}),0)'"
    steps = graph.split(",drawbox")[0].split(",")
    interlace = [] if picture == "match" and case.format == "1080i5994" else ["interlace=scan=tff:lowpass=off"] if case.interlaced else []
    if interlace:
        flash = f"drawbox=color=white:t=fill:enable='lt(mod(n,{2 * every}),2)'"
    # The camera's file is 1080i29.97 with no exact clock of its own.
    if picture == "match" and case.format == "1080i5994":
        steps = ["fps=30000/1001", *steps]
    period = marker_period(case)
    beep = f"0.1*sin(2*PI*3000*t)*lt(mod(t+0.000001,{period.numerator}/{period.denominator}),0.04)"
    tones = [f"{TONE_VOLUME_LINEAR}*sin(2*PI*{hz}*t)" for hz in CHANNEL_FREQUENCIES_HZ[:case.channels]]
    tones = [f"{tone}+{beep}" for tone in tones]
    pairs = [f"aevalsrc=exprs='{tones[n]}|{tones[n + 1]}':c=stereo:s={SAMPLE_RATE}[a{n // 2}]" for n in range(0, case.channels, 2)]
    scan = ["-flags", "+ildct+ilme", "-x264-params", "tff=1"] if case.interlaced else []
    color = "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709"
    return ["ffmpeg", "-nostdin", "-v", "warning", "-stream_loop", "-1", *[a for a in video if a not in ("-ss", "0")],
            "-filter_complex", ";".join([f"[0:v:0]{','.join([*steps, flash, *interlace, color])}[v]", *pairs]),
            "-map", "[v]", *[a for n in range(len(pairs)) for a in ("-map", f"[a{n}]")],
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-threads", "3", "-b:v", "10M", "-maxrate", "10M",
            "-bufsize", "10M", "-g", str(every), *scan, "-c:a", "aac", "-b:a", "128k", "-f", "mpegts", "pipe:1"]


def pace_command(uri: str, passphrase: str) -> list[str]:
    """FFmpeg's own pacing strays from the clock inside the stream by up to 0.5 s; an encoder's does not."""
    return ["gst-launch-1.0", "-q", "fdsrc", "fd=0", "!", "tsparse", "set-timestamps=true", "alignment=7", "!", "queue", "!",
            "srtsink", f"uri={uri}", f"passphrase={passphrase}", "latency=200", "sync=true"]


def decoded_window(path: Path) -> Path:
    """Eight seconds to look at closely. Copying packets instead would move the sound of an MP4 by up to one AAC frame."""
    window = path.with_name(f"{path.stem}_window.nut")
    # Low priority: the checks may lag, the senders on the same machine may not.
    subprocess.run(["nice", "-n", "15", "ffmpeg", "-nostdin", "-v", "error", "-y", "-i", str(path), "-ss", "20", "-t", "8",
                    "-map", "0", "-fps_mode", "passthrough", "-enc_time_base:v", "demux", "-c:v", "libx264", "-threads", "2",
                    "-preset", "ultrafast", "-qp", "10", "-c:a", "pcm_f32le", str(window)],
                   check=True, timeout=120, stderr=subprocess.DEVNULL)
    return window


class Program:
    def __init__(self, index: int, args: argparse.Namespace, log: Log, pool: ThreadPoolExecutor) -> None:
        self.case, self.args, self.log, self.pool = PROGRAMS[index], args, log, pool
        self.name = f"program{index + 1}"
        self.input_port, self.api_port, self.output_port = ports(index)
        self.dir = args.out / self.name
        self.dir.mkdir(parents=True, exist_ok=True)
        self.senders: list[subprocess.Popen[bytes]] = []
        self.is_stopping = False
        self.last_fault = 0.0
        self.is_shuffled = False
        self.last_reroute = 0.0
        first, *others = SHUFFLED[self.case.channels]
        # The highest tone would mask the beep in the first position, where sync is measured.
        self.shuffled_order = (*others, first)

    def start_receiver(self) -> None:
        self.receiver = subprocess.Popen(
            ["gst-launch-1.0", "-q", "srtsrc", f"uri=srt://0.0.0.0:{self.output_port}?mode=listener", f"passphrase={self.args.keys.passphrase}",
             "latency=200", "!", "fdsink", "fd=1", "sync=false"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def start_slicing(self) -> None:
        threading.Thread(target=self._slice, daemon=True).start()

    def start_sender(self) -> None:
        self._kill(self.senders)
        if self.name == UNEVEN:
            self._start_uneven_sender()
            return
        uri = f"srt://{self.args.engine}:{self.input_port}?mode=caller"
        with open(self.dir / "sender.log", "ab") as log:
            source = subprocess.Popen(signal_command(self.case, self.args.sources), stdout=subprocess.PIPE, stderr=log)
            pacer = subprocess.Popen(pace_command(uri, self.args.keys.passphrase), stdin=source.stdout, stdout=log, stderr=log)
        # Only the pacer may hold the pipe, or the source would outlive it.
        assert source.stdout is not None
        source.stdout.close()
        self.senders = [source, pacer]

    def _start_uneven_sender(self) -> None:
        uri = (f"srt://{self.args.engine}:{self.input_port}?mode=caller&latency=200000&pkt_size=1316"
               f"&passphrase={self.args.keys.passphrase}")
        command = signal_command(self.case, self.args.sources)[:-1]
        command.insert(command.index("-i"), "-re")
        with open(self.dir / "sender.log", "ab") as log:
            self.senders = [subprocess.Popen([*command, uri], stdout=log, stderr=log)]

    def srt_order(self, is_shuffled: bool) -> tuple[int, ...]:
        return self.shuffled_order if is_shuffled else tuple(range(1, self.case.channels + 1))

    def remember_mapping(self) -> None:
        """What the program file says, to go back to it."""
        self.original_mapping = self._request("/v1/status")["audio_mapping"]["destinations"]

    def reroute(self) -> None:
        """Turns the shuffling on or off on air, as an operator would."""
        shuffled = [position_mapping("srt", self.shuffled_order), position_mapping("rtmp", SHUFFLED_STEREO)]
        destinations = self.original_mapping if self.is_shuffled else shuffled
        body = json.dumps({"command": "set_audio_mapping", "update": {"destinations": destinations}}).encode()
        self._request("/v1/command", body)
        self.is_shuffled = not self.is_shuffled
        self.last_reroute = time.time()

    def lose_sender(self) -> None:
        self._kill(self.senders)
        time.sleep(5)
        self.start_sender()

    def stall_sender(self) -> None:
        """Shorter than the engine waits before it hangs up: the same session goes on, with a rush."""
        for signum in (signal.SIGSTOP, signal.SIGCONT):
            for process in self.senders:
                process.send_signal(signum)
            time.sleep(1.5 if signum == signal.SIGSTOP else 0)

    def lose_receiver(self) -> None:
        self._kill([self.receiver])
        time.sleep(5)
        self.start_receiver()

    def is_healthy(self) -> bool:
        status = self.status()
        return status is not None and is_on_air(status["liveness"]) and all(
            destination["state"]["state"] == "streaming" for destination in status["destinations"])

    def is_sending(self) -> bool:
        return all(process.poll() is None for process in self.senders)

    def _request(self, path: str, body: bytes | None = None) -> dict:
        request = urllib.request.Request(f"http://{self.args.engine}:{self.api_port}{path}", body, {
            "Authorization": f"Bearer {self.args.keys.token}", "Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=3) as response:
            return json.loads(response.read())

    def status(self) -> dict | None:
        try:
            return self._request("/v1/status")
        except (OSError, ValueError):
            return None

    def _slice(self) -> None:
        index = 0
        while not self.is_stopping:
            path = self.dir / f"srt_{index}.ts"
            started = time.time()
            with open(path, "wb") as segment:
                while time.time() - started < SEGMENT_S:
                    receiver = self.receiver
                    chunk = receiver.stdout.read(188 * 700) if receiver.stdout else b""
                    if chunk:
                        segment.write(chunk)
                    elif self.is_stopping:
                        return
                    elif self.name == FAULTY:
                        time.sleep(0.2)
                    else:
                        self.log.problem(f"{self.name}: SRT receiver ended")
                        return
            self.submit("SRT", path, started)
            index += 1

    def submit(self, output: str, path: Path, started: float) -> None:
        # A minute with a fault shows the fault, not the engine.
        has_fault = started < self.last_fault + RECOVERY_S
        if started < self.args.started or self.is_stopping or has_fault:
            path.unlink(missing_ok=True)
            return
        # The minute of a change has both orders: picture and continuity still count, channels do not.
        has_reroute = started < self.last_reroute + REROUTE_MARGIN_S
        self.pool.submit(self._check, output, path, None if has_reroute else self.is_shuffled)

    def _check(self, output: str, path: Path, is_shuffled: bool | None) -> None:
        report = Report()
        checked = self.log.count(f"{self.name} {output} minutes checked")
        try:
            self._inspect(output, path, report)
            if is_shuffled is None:
                self.log.count(f"{self.name} {output} minutes with a routing change")
            elif checked % DEEP_EVERY == 0:
                self._inspect_content(output, path, report, is_shuffled)
                self.log.count(f"{self.name} {output} channels checked, shuffling {'on' if is_shuffled else 'off'}")
        except (CheckFailed, OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError) as error:
            report.check(f"{output}: check ran", False, f"{error!r:.300}")
        self.log.write("checks", program=self.name, output=output, minute=checked, lines=[line.strip() for line in report.lines])
        if report.failed:
            failures = "; ".join(line.strip() for line in report.lines if "[FAIL]" in line)
            self.log.problem(f"{self.name} {path.name}: {failures:.600}")
            if self.log.count("evidence") <= MAX_EVIDENCE:
                shutil.copy(path, self.args.out / f"{self.name}-{path.name}")
        path.unlink(missing_ok=True)

    def _inspect(self, output: str, path: Path, report: Report) -> None:
        is_srt = output == "SRT"
        codec = self.case.codecs[0 if is_srt else 1]
        if is_srt:
            errors = analyze_transport(path).continuity_errors
            report.check("SRT: continuity counters", errors == 0, f"{errors} errors")
        check_picture(report, output, path, self.case, codec)

    def _inspect_content(self, output: str, path: Path, report: Report, is_shuffled: bool) -> None:
        window = decoded_window(path)
        try:
            offsets = measure_offsets(window)
            if offsets and max(offsets) - min(offsets) > UNSTEADY_MS and self.name != UNEVEN:
                self.log.write("unsteady", program=self.name, output=output, file=path.name, offsets_ms=[round(o, 1) for o in offsets])
                if self.log.count("unsteady") <= MAX_EVIDENCE:
                    shutil.copy(path, self.args.out / f"unsteady-{self.name}-{path.name}")
            check_delay(report, output, window, self.case, float(marker_period(self.case)) * 1000)
            if self.name in (UNEVEN, FAULTY):
                self._check_tones(output, window, report)
                return
            stereo = expected_positions(SHUFFLED_STEREO) if is_shuffled else expected_mix()
            check_channels(report, output, window, expected_positions(self.srt_order(is_shuffled)) if output == "SRT" else stereo)
        finally:
            for leftover in window.parent.glob(f"{window.stem}*"):
                leftover.unlink()

    def _check_tones(self, output: str, window: Path, report: Report) -> None:
        """Following an uneven sender, or catching up after a stall, shifts the pitch by up to 0.25%: the exact analyzer takes it for loss."""
        expected = [CHANNEL_FREQUENCIES_HZ[n - 1] for n in self.srt_order(False)] if output == "SRT" else CHANNEL_FREQUENCIES_HZ[:2]
        heard = decode_channels(window, len(expected) // 2, 0, 8)
        spectrum = np.abs(np.fft.rfft(heard * np.hanning(len(heard))[:, None], axis=0))
        strongest = spectrum.argmax(axis=0) * SAMPLE_RATE / len(heard)
        is_right = all(abs(tone / hz - 1) < 0.01 for tone, hz in zip(strongest, expected))
        level = float(np.sqrt((heard ** 2).mean(axis=0)).min())
        report.check(f"{output}: each channel in its place", is_right and level > TONE_VOLUME_LINEAR / 2,
                     f"{[round(float(tone)) for tone in strongest]} Hz, quietest {level:.3f}")

    def stop(self) -> None:
        self.is_stopping = True
        self._kill([*self.senders, self.receiver])

    @staticmethod
    def _kill(processes: list[subprocess.Popen[bytes]]) -> None:
        for process in processes:
            process.kill()
            process.wait()


class Faults:
    """Breaks one program at a time of its own, so that its recovery and the calm of the others both count."""

    def __init__(self, program: Program, log: Log) -> None:
        self.program, self.log, self.done = program, log, 0

    def next(self) -> None:
        action = (self.program.lose_sender, self.program.lose_receiver, self.program.stall_sender)[self.done % 3]
        self.done += 1
        self.program.last_fault = time.time()
        action()
        restored = time.time()
        while not self.program.is_healthy() and time.time() - restored < RECOVERY_S:
            time.sleep(0.2)
        seconds = round(time.time() - restored, 1)
        self.program.last_fault = time.time()
        self.log.write("events", fault=action.__name__, recovered_s=seconds)
        self.log.count(f"{action.__name__} recovered" if seconds < RECOVERY_S else f"{action.__name__} not recovered")
        if seconds >= RECOVERY_S:
            self.log.problem(f"{self.program.name}: not back {RECOVERY_S:.0f} s after {action.__name__}")


def start_rtmp_server(args: argparse.Namespace) -> subprocess.Popen[bytes]:
    config = args.out / "mediamtx.yml"
    paths = "".join(f"  program{index + 1}/{args.keys.stream_key}:\n" for index in range(len(PROGRAMS)))
    write_private(config, f"""
rtmpAddress: :{RTMP_PORT}
rtsp: no
hls: no
webrtc: no
srt: no
moq: no
authInternalUsers:
  - user: any
    ips: [{args.engine}]
    permissions:
      - action: publish
pathDefaults:
  record: yes
  recordFormat: fmp4
  recordPath: {args.out}/rtmp/%path/%s-%f
  recordPartDuration: 200ms
  recordSegmentDuration: {SEGMENT_S:.0f}s
paths:
{paths}""")
    with open(args.out / "rtmp_server.log", "ab") as log:
        return subprocess.Popen(["mediamtx", str(config)], stdout=log, stderr=log)


def collect_recordings(programs: list[Program], args: argparse.Namespace, seen: set[Path]) -> None:
    """A recording is complete once the next one exists."""
    for program in programs:
        for path in sorted((args.out / "rtmp" / program.name).rglob("*[0-9].mp4"))[:-1]:
            if path not in seen:
                seen.add(path)
                program.submit("RTMP", path, float(path.stem.replace("-", ".")))


def take_sample(programs: list[Program], log: Log, minutes: float) -> dict[str, dict]:
    sample = {}
    for program in programs:
        status = program.status()
        if not program.is_sending():
            log.problem(f"{program.name}: the test sender died")
            program.start_sender()
        if status is None:
            log.problem(f"{program.name}: engine does not answer")
            continue
        liveness = status["liveness"]
        sample[program.name] = {
            **liveness, "input_sync": status["input_sync"], "output_buffer": status["output_buffer"],
            "late_units_total": status["output_buffer"]["late_units_total"],
            "failures": {d["id"]: d["failures_total"] for d in status["destinations"]}}
        # Right after a fault of its own, an alert is the correct answer.
        has_fault = time.time() < program.last_fault + RECOVERY_S
        if status["input_sync"]["level"] == "alert" and not has_fault:
            log.problem(f"{program.name}: sync alert {status['input_sync']}")
    log.write("samples", minutes=round(minutes, 1), load=os.getloadavg()[0], **sample)
    return sample


def judge(first: dict[str, dict], last: dict[str, dict], log: Log, minutes: float) -> dict:
    problems = list(log.problems)
    for name, before in first.items():
        after = last.get(name, before)
        counters = () if name == FAULTY else ("ingest_frames_dropped_total", "ingest_audio_late_total", "ingest_sessions_total", "failures", "late_units_total",
                                                "audio_encoder_drops_total")
        changed = [key for key in counters if after[key] != before[key]]
        problems += [f"{name}: {key} went from {before[key]} to {after[key]}" for key in changed]
        growth = after["process_rss_bytes"] - before["process_rss_bytes"]
        if growth > MAX_MEMORY_GROWTH_BYTES:
            problems.append(f"{name}: memory grew by {growth / 1e6:.0f} MB")
        if not is_on_air(after):
            problems.append(f"{name}: input not on air")
    if len(first) != len(PROGRAMS):
        problems.append("a program never answered")
    return {"passed": not problems, "minutes": round(minutes, 1), "problems": problems, "counts": log.counts, "first": first, "last": last}


def watch(args: argparse.Namespace) -> int:
    args.out.mkdir(parents=True, exist_ok=True)
    args.started = math.inf
    log, pool, stop = Log(args.out), ThreadPoolExecutor(4), threading.Event()
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, lambda *_: stop.set())
    programs = [Program(index, args, log, pool) for index in range(len(PROGRAMS))]
    server = start_rtmp_server(args)
    seen: set[Path] = set()
    first: dict[str, dict] = {}
    last: dict[str, dict] = {}
    minutes = 0.0
    try:
        for program in programs:
            program.start_receiver()
            program.start_slicing()
            program.start_sender()
        # Reconnections with backoff, the longest delay, and the first full pictures.
        stop.wait(45)
        rerouted = [program for program in programs if program.case.order == "shuffled"]
        for program in rerouted:
            program.remember_mapping()
            program.reroute()
        next_reroute = time.time() + REROUTE_EVERY_S
        faults = Faults(next(program for program in programs if program.name == FAULTY), log)
        next_fault = time.time() + args.fault_every
        args.started = time.time()
        first = last = take_sample(programs, log, 0)
        while minutes * 60 < args.seconds and not stop.wait(SAMPLE_S):
            minutes = (time.time() - args.started) / 60
            if time.time() >= next_fault:
                next_fault += args.fault_every
                faults.next()
            if time.time() >= next_reroute:
                next_reroute += REROUTE_EVERY_S
                program = min(rerouted, key=lambda one: one.last_reroute)
                program.reroute()
                log.count(f"{program.name} routing changes")
            last = take_sample(programs, log, minutes) or last
            collect_recordings(programs, args, seen)
            (args.out / "summary.json").write_text(json.dumps(judge(first, last, log, minutes), indent=2) + "\n")
    finally:
        for program in programs:
            program.stop()
        server.kill()
        pool.shutdown(wait=True)
    summary = judge(first, last, log, minutes)
    (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({key: summary[key] for key in ("passed", "minutes", "problems", "counts")}, indent=2))
    return 0 if summary["passed"] else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    writer = commands.add_parser("write")
    writer.add_argument("--far", required=True)
    watcher = commands.add_parser("watch")
    watcher.add_argument("--sources", type=Path, required=True)
    watcher.add_argument("--seconds", type=float, default=3600)
    watcher.add_argument("--fault-every", type=float, default=FAULT_EVERY_S)
    watcher.add_argument("--engine", required=True, help="IP address")
    watcher.add_argument("--secrets", type=Path, required=True)
    for command in (writer, watcher):
        command.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "write":
        write(args)
        return 0
    args.keys = Secrets(**json.loads(args.secrets.read_text()))
    return watch(args)


if __name__ == "__main__":
    sys.exit(main())
