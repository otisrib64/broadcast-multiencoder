"""MPEG-TS transport checks on raw captures: continuity counters, PCR, and muxrate."""
from __future__ import annotations

import json
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Final

PACKET: Final[int] = 188
NULL_PID: Final[int] = 0x1FFF
PCR_HZ: Final[int] = 27_000_000
PCR_CYCLE: Final[int] = (2**33) * 300
PTS_CYCLE: Final[int] = 2**33
TICKS_PER_MS: Final[float] = 90.0


@dataclass(frozen=True)
class TransportReport:
    packets: int
    continuity_errors: int
    max_pcr_gap_ms: float
    pcr_regressions: int
    muxrate_kbps: float
    null_ratio: float


def _pcr(packet: bytes) -> int | None:
    has_adaptation = packet[3] & 0x20
    if not has_adaptation or packet[4] < 7 or not packet[5] & 0x10:
        return None
    base = int.from_bytes(packet[6:10], "big") << 1 | packet[10] >> 7
    return base * 300 + ((packet[10] & 1) << 8 | packet[11])


def analyze_transport(path: Path) -> TransportReport:
    data = path.read_bytes()
    start = next(i for i in range(PACKET) if data[i] == 0x47 and data[i + PACKET] == 0x47)
    last_packets: dict[int, bytes] = {}
    errors = nulls = regressions = count = 0
    pcrs: list[tuple[int, int]] = []
    for offset in range(start, len(data) - PACKET + 1, PACKET):
        packet = data[offset : offset + PACKET]
        count += 1
        pid = (packet[1] & 0x1F) << 8 | packet[2]
        if pid == NULL_PID:
            nulls += 1
            continue
        if packet[3] & 0x10:
            previous = last_packets.get(pid)
            # ISO 13818-1 2.4.3.3 allows a packet to be sent twice with the same counter.
            is_repeat = previous == packet
            if previous and not is_repeat and packet[3] & 0x0F != (previous[3] + 1) % 16:
                errors += 1
            last_packets[pid] = packet
        pcr = _pcr(packet)
        if pcr is not None:
            pcrs.append((offset, pcr))
    gaps = []
    elapsed = 0
    for (_, previous), (_, current) in zip(pcrs, pcrs[1:]):
        delta = (current - previous) % PCR_CYCLE
        if delta > PCR_CYCLE // 2:
            regressions += 1
            continue
        gaps.append(delta)
        elapsed += delta
    span_bits = (pcrs[-1][0] - pcrs[0][0]) * 8
    return TransportReport(
        packets=count,
        continuity_errors=errors,
        max_pcr_gap_ms=max(gaps) / (PCR_HZ / 1000),
        pcr_regressions=regressions,
        muxrate_kbps=span_bits / (elapsed / PCR_HZ) / 1000,
        null_ratio=nulls / count,
    )


@dataclass(frozen=True)
class TimelineReport:
    packets: int
    duration_s: float
    max_gap_ms: float
    non_monotonic_dts: int


def analyze_timeline(path: Path, selector: str) -> TimelineReport:
    """DTS (not PTS) must increase strictly: PTS legitimately reorders with B-frames."""
    command = ["ffprobe", "-v", "error", "-select_streams", selector, "-show_entries",
               "packet=pts_time,dts_time", "-of", "json", str(path)]
    output = subprocess.run(command, capture_output=True, text=True, timeout=60, check=True).stdout
    packets = json.loads(output)["packets"]
    times = [float(p.get("dts_time", p.get("pts_time"))) for p in packets if "pts_time" in p]
    wrap = PTS_CYCLE / 90_000
    deltas = []
    for previous, current in zip(times, times[1:]):
        delta = current - previous
        deltas.append(delta + wrap if delta < -wrap / 2 else delta)
    return TimelineReport(
        packets=len(times),
        duration_s=sum(deltas),
        max_gap_ms=max(deltas) * 1000,
        non_monotonic_dts=sum(1 for d in deltas if d <= 0),
    )
