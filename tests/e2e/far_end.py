#!/usr/bin/env python3
"""The other end of the network: sends to four engines on another machine and checks what comes back.

Usage, first on the machine with the GPU, then on this one:
  far_end.py write --far THIS_HOST --out DIR     (one directory per engine: program.yaml and env; and secrets.json)
  far_end.py watch --engine ENGINE_ADDRESS --secrets secrets.json --sources DIR --out DIR [--seconds S]

Every `write` makes new secrets. Copy secrets.json to this machine: both ends listen on the network.

Every minute of each output is checked for gaps, codec, raster, sync, and the place of each channel.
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
from pathlib import Path
from typing import Final

from combinations import (FORMATS, SAMPLE_RATE, Case, case_yaml, check_channels, check_delay, check_picture, picture_filter,
                          picture_input)
from rig import CheckFailed, expected_mix, expected_positions
from run import Report
from transport import analyze_transport

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "media"))
from channels import CHANNEL_FREQUENCIES_HZ, TONE_VOLUME_LINEAR  # noqa: E402

PROGRAMS: Final[tuple[Case, ...]] = (
    Case("bunny", "1080p5994", 8, "straight", (0, 0), ("h264", "h264"), 2, "native"),
    Case("match", "1080i5994", 16, "straight", (0, 200), ("h265", "av1"), 2, "native"),
    Case("bunny", "1080i50", 16, "straight", (300, 0), ("h264", "av1"), 0, "to720"),
    Case("match", "720p5994", 8, "straight", (1000, 1200), ("h265", "h264"), 2, "native"),
)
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


def signal_command(case: Case, sources: Path) -> list[str]:
    picture, video = picture_input(case.picture, sources)
    if picture == "pattern":
        raise SystemExit(f"no {case.picture} footage in {sources}")
    rate = FORMATS[case.format]
    pictures = rate / 2 if case.interlaced else rate
    # One flash and one beep per whole number of pictures: exact however long the test.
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
    period = every / pictures
    beep = f"0.1*sin(2*PI*3000*t)*lt(mod(t+0.000001,{period.numerator}/{period.denominator}),0.04)"
    tones = [f"{TONE_VOLUME_LINEAR}*sin(2*PI*{hz}*t)" for hz in CHANNEL_FREQUENCIES_HZ[:case.channels]]
    tones[0] += f"+{beep}"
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


def decoded_window(path: Path, is_interlaced: bool) -> Path:
    """Eight seconds to look at closely. Copying packets instead would move the sound of an MP4 by up to one AAC frame."""
    window = path.with_name(f"{path.stem}_window.nut")
    interlacing = ["-flags", "+ildct+ilme", "-x264-params", "tff=1"] if is_interlaced else []
    # Low priority: the checks may lag, the senders on the same machine may not.
    subprocess.run(["nice", "-n", "15", "ffmpeg", "-nostdin", "-v", "error", "-y", "-i", str(path), "-ss", "20", "-t", "8",
                    "-map", "0", "-fps_mode", "passthrough", "-enc_time_base:v", "demux", "-c:v", "libx264", "-threads", "2",
                    "-preset", "ultrafast", "-qp", "10", *interlacing, "-c:a", "pcm_f32le", str(window)],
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

    def start_receiver(self) -> None:
        self.receiver = subprocess.Popen(
            ["gst-launch-1.0", "-q", "srtsrc", f"uri=srt://0.0.0.0:{self.output_port}?mode=listener", f"passphrase={self.args.keys.passphrase}",
             "latency=200", "!", "fdsink", "fd=1", "sync=false"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        threading.Thread(target=self._slice, daemon=True).start()

    def start_sender(self) -> None:
        self._kill(self.senders)
        uri = f"srt://{self.args.engine}:{self.input_port}?mode=caller"
        with open(self.dir / "sender.log", "ab") as log:
            source = subprocess.Popen(signal_command(self.case, self.args.sources), stdout=subprocess.PIPE, stderr=log)
            pacer = subprocess.Popen(pace_command(uri, self.args.keys.passphrase), stdin=source.stdout, stdout=log, stderr=log)
        # Only the pacer may hold the pipe, or the source would outlive it.
        assert source.stdout is not None
        source.stdout.close()
        self.senders = [source, pacer]

    def is_sending(self) -> bool:
        return all(process.poll() is None for process in self.senders)

    def status(self) -> dict | None:
        request = urllib.request.Request(f"http://{self.args.engine}:{self.api_port}/v1/status", headers={"Authorization": f"Bearer {self.args.keys.token}"})
        try:
            with urllib.request.urlopen(request, timeout=3) as response:
                return json.loads(response.read())
        except (OSError, ValueError):
            return None

    def _slice(self) -> None:
        assert self.receiver.stdout is not None
        index = 0
        while not self.is_stopping:
            path = self.dir / f"srt_{index}.ts"
            started = time.time()
            with open(path, "wb") as segment:
                while time.time() - started < SEGMENT_S:
                    chunk = self.receiver.stdout.read(188 * 700)
                    if not chunk:
                        if not self.is_stopping:
                            self.log.problem(f"{self.name}: SRT receiver ended")
                        return
                    segment.write(chunk)
            self.submit("SRT", path, started)
            index += 1

    def submit(self, output: str, path: Path, started: float) -> None:
        if started < self.args.started or self.is_stopping:
            path.unlink(missing_ok=True)
            return
        self.pool.submit(self._check, output, path)

    def _check(self, output: str, path: Path) -> None:
        report = Report()
        try:
            self._inspect(output, path, report)
        except (CheckFailed, OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError) as error:
            report.check(f"{output}: check ran", False, f"{error!r:.300}")
        checked = self.log.count(f"{self.name} {output} minutes checked")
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
        window = decoded_window(path, self.case.interlaced and self.case.output == "native")
        try:
            check_delay(report, output, window, self.case)
            check_channels(report, output, window, expected_positions(range(1, self.case.channels + 1)) if is_srt else expected_mix())
        finally:
            for leftover in self.dir.glob(f"{window.stem}*"):
                leftover.unlink()

    def stop(self) -> None:
        self.is_stopping = True
        self._kill([*self.senders, self.receiver])

    @staticmethod
    def _kill(processes: list[subprocess.Popen[bytes]]) -> None:
        for process in processes:
            process.kill()
            process.wait()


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
            **{key: liveness[key] for key in ("ingest_frames_dropped_total", "ingest_sessions_total", "contingency_slate_active", "process_rss_bytes")},
            "failures": {d["id"]: d["failures_total"] for d in status["destinations"]}}
    log.write("samples", minutes=round(minutes, 1), load=os.getloadavg()[0], **sample)
    return sample


def judge(first: dict[str, dict], last: dict[str, dict], log: Log, minutes: float) -> dict:
    problems = list(log.problems)
    for name, before in first.items():
        after = last.get(name, before)
        changed = [key for key in ("ingest_frames_dropped_total", "ingest_sessions_total", "failures") if after[key] != before[key]]
        problems += [f"{name}: {key} went from {before[key]} to {after[key]}" for key in changed]
        if after["contingency_slate_active"]:
            problems.append(f"{name}: slate on air")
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
            program.start_sender()
        # Reconnections with backoff, the longest delay, and the first full pictures.
        stop.wait(45)
        args.started = time.time()
        first = last = take_sample(programs, log, 0)
        while minutes * 60 < args.seconds and not stop.wait(SAMPLE_S):
            minutes = (time.time() - args.started) / 60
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
