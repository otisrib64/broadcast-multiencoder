#!/usr/bin/env python3
"""Several programs at once, 16 channels each, and every one with its own order of channels.

Usage: programs.py [--encoder nvenc] [--programs 4] [--seed 1]

Each program has its own sender, engine, SRT output with 16 channels, and RTMP output with two. The
order changes on air. Then one engine is killed: the others must not notice, and it must come back
with its order. Every channel of every recording is checked, before and after the change.
"""
from __future__ import annotations

import argparse
import os
import random
import signal
import subprocess
import sys
import time
import traceback
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Final

from rig import CheckFailed, Rig, cut, expected_positions, feed
from run import (PORTS_PER_SCENARIO, SETTLE_S, Report, check_channels, check_continuous, check_sync, check_transport,
                 finish, live_spans, on_air, position_mapping)

BASE_PORT: Final[int] = 25000
CHANNELS: Final[int] = 16
# Only this input channel carries the beep that measures sync.
BEEP_CHANNEL: Final[int] = 1
SECOND_ORDER_AT_S: Final[float] = 9
CRASH_AT_S: Final[float] = 16
END_AT_S: Final[float] = 38
# Decoding eight recordings of 1080p at once would starve itself.
ANALYSES: Final[int] = 3


@dataclass(frozen=True)
class Order:
    """The program channel at each position of both destinations."""
    srt: tuple[int, ...]
    rtmp: tuple[int, ...]

    def mapping(self) -> list[dict]:
        return [position_mapping("srt", self.srt), position_mapping("rtmp", self.rtmp)]


@dataclass
class Program:
    rig: Rig
    report: Report
    first: Order
    second: Order
    capture: Path = Path()
    after_crash: Path = Path()


def random_order(source: random.Random) -> Order:
    channels = list(range(1, CHANNELS + 1))
    stereo = [BEEP_CHANNEL, source.choice(channels[1:])]
    return Order(tuple(source.sample(channels, CHANNELS)), tuple(source.sample(stereo, 2)))


def set_order(program: Program, order: Order) -> None:
    program.rig.command("set_audio_mapping", update={"destinations": order.mapping()})


def go_live(program: Program) -> None:
    program.capture = on_air(program.rig)
    program.rig.start_sender(END_AT_S + 9)
    program.rig.wait_live()


def crash_and_return(program: Program) -> None:
    rig = program.rig
    os.kill(rig.engine_process(), signal.SIGKILL)
    rig.wait_exit("engine", 10)
    for name in ("sender", "srt_receiver"):
        rig.signal(name, signal.SIGKILL)
        rig.wait_exit(name, 5)
    program.after_crash = rig.start_srt_receiver("after_crash.ts")
    time.sleep(0.5)
    rig.start_engine()
    rig.wait_streaming("srt", "rtmp")
    mapping = rig.status()["audio_mapping"]["destinations"]
    program.report.check("comes back with its order after a crash", mapping == program.second.mapping())
    rig.start_sender(END_AT_S)
    rig.wait_live()


def analyze(program: Program, is_crashed: bool) -> None:
    report, capture = program.report, program.capture
    if not is_crashed:
        check_transport(report, capture, channels=CHANNELS)
        check_continuous(report, "SRT", capture, pairs=CHANNELS // 2)
    live_at, _ = live_spans(report, "SRT", capture)[0]
    # The same moments in both recordings, which do not begin together.
    recordings = [("SRT", capture, program.first.srt, program.second.srt)]
    recording = program.rig.rtmp_recordings()[0]
    recordings.append(("RTMP", recording, program.first.rtmp, program.second.rtmp))
    if not is_crashed:
        check_continuous(report, "RTMP", recording)
    for name, path, first, second in recordings:
        at = live_at if name == "SRT" else live_spans(report, name, path)[0][0]
        before = cut(path, at + 2 + SETTLE_S, 4, f"{name}_first.ts")
        after = cut(path, at + SECOND_ORDER_AT_S + 1 + SETTLE_S, 4, f"{name}_second.ts")
        for label, part, order in (("first order", before, first), ("second order", after, second)):
            check_channels(report, f"{name}: {label}", part, expected_positions(order))
            check_sync(report, f"{name}: {label}", part, beep_position=order.index(BEEP_CHANNEL))


def analyze_return(program: Program) -> None:
    """What the engine says about its order is not proof: it is heard in the recording."""
    report, capture = program.report, program.after_crash
    at = live_spans(report, "SRT after the crash", capture)[0][0]
    part = cut(capture, at + 2 + SETTLE_S, 4, "after_crash_part.ts")
    check_channels(report, "SRT after the crash", part, expected_positions(program.second.srt))
    check_sync(report, "SRT after the crash", part, beep_position=program.second.srt.index(BEEP_CHANNEL))


def for_each(programs: list[Program], action: Callable[[Program], None], at_once: int) -> None:
    def guarded(program: Program) -> None:
        try:
            action(program)
        except (CheckFailed, OSError, subprocess.SubprocessError, KeyError, IndexError, TypeError, ValueError):
            program.report.check("completed", False, traceback.format_exc(limit=4))
    with ThreadPoolExecutor(at_once) as pool:
        list(pool.map(guarded, programs))


def run(programs: list[Program]) -> None:
    everyone = len(programs)
    *healthy, crashed = programs
    for_each(programs, go_live, everyone)
    started = time.monotonic()
    def wait_until(seconds: float) -> None:
        time.sleep(max(0.0, started + seconds - time.monotonic()))
    for_each(programs, lambda p: set_order(p, p.first), everyone)
    wait_until(SECOND_ORDER_AT_S)
    for_each(programs, lambda p: set_order(p, p.second), everyone)
    wait_until(CRASH_AT_S)
    for_each([crashed], crash_and_return, 1)
    wait_until(END_AT_S)
    for_each(programs, lambda p: finish(p.report, p.rig), everyone)
    for_each(programs, lambda p: analyze(p, p is crashed), ANALYSES)
    for_each([crashed], analyze_return, 1)
    for program in healthy:
        restarts = [e for e in program.rig.events("destination_state") if e["status"]["state"] == "reconnecting"]
        program.report.check("did not notice the crash of its neighbour", not restarts, len(restarts))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--encoder", choices=("x264", "openh264", "nvenc"), default="nvenc")
    parser.add_argument("--programs", type=int, default=4)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    feed(interlaced=False)
    orders = random.Random(args.seed)
    rigs = [Rig(f"program{n + 1}", BASE_PORT + n * PORTS_PER_SCENARIO, args.encoder, channels=CHANNELS, keeps_state=True)
            for n in range(args.programs)]
    programs = [Program(rig, Report(), random_order(orders), random_order(orders)) for rig in rigs]
    try:
        run(programs)
    finally:
        for rig in rigs:
            rig.__exit__()
    for number, program in enumerate(programs, 1):
        print(f"{'FAIL' if program.report.failed else 'PASS'} program {number} of {args.programs}, seed {args.seed}")
        print("\n".join(program.report.lines), flush=True)
    return 1 if any(program.report.failed for program in programs) else 0


if __name__ == "__main__":
    sys.exit(main())
