"""MPEG-TS transport checks and fault-injection helpers on raw captures.

Checks continuity counters, Program Clock Reference (PCR) spacing and
regressions, DTS/PTS vs PCR timing, muxrate, and per-stream timelines for
both live acceptance runs and unit tests. Also rewrites MPEG-TS bytes to
inject clock wraps, stray timestamps, stalled tracks, and missing audio.
"""
from __future__ import annotations

import json
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Final

PACKET: Final[int] = 188
# 13-bit Packet Identifier (PID) reserved for null stuffing packets in constant-bitrate MPEG-TS muxes.
NULL_PID: Final[int] = 0x1FFF
# Frequency of the 27 MHz PCR (Program Clock Reference) embedded in adaptation fields.
PCR_HZ: Final[int] = 27_000_000
# Modulus of the full PCR counter (33-bit base at 90 kHz x 300 ticks per base tick).
PCR_CYCLE: Final[int] = (2**33) * 300
# Modulus of 33-bit 90 kHz PTS/DTS (Presentation/Decoding Timestamp); wraps every ~26.5 h.
PTS_CYCLE: Final[int] = 2**33
TICKS_PER_MS: Final[float] = 90.0
# Tolerance (s) for per-track rounding when cutting a window; one lost AAC frame is 21.3 ms.
REMUX_ROUNDING_S: Final[float] = 0.001


@dataclass(frozen=True)
class TransportReport:
    """Summary of raw MPEG-TS packet-level checks returned by `analyze_transport`."""

    packets: int
    continuity_errors: int
    max_pcr_gap_ms: float
    late_pes: int
    timed_pes: int
    pcr_regressions: int
    muxrate_kbps: float
    null_ratio: float


def _pcr(packet: bytes) -> int | None:
    """Extracts the 27 MHz PCR value from a 188-byte packet, or `None` if absent."""
    has_adaptation = packet[3] & 0x20
    if not has_adaptation or packet[4] < 7 or not packet[5] & 0x10:
        return None
    base = int.from_bytes(packet[6:10], "big") << 1 | packet[10] >> 7
    return base * 300 + ((packet[10] & 1) << 8 | packet[11])


def decode_time(packet: bytes) -> int | None:
    """Returns the 90 kHz DTS (or PTS when DTS is absent) of a PES start packet, or `None`.

    PES (Packetized Elementary Stream) wraps coded video or audio inside TS packets.
    Only inspects packets with the Payload Unit Start Indicator (PUSI) and a
    payload containing a PES start code with a PTS (and optional DTS) field.
    """
    if not packet[1] & 0x40 or not packet[3] & 0x10:
        return None
    start = 5 + packet[4] if packet[3] & 0x20 else 4
    pes = packet[start:]
    if len(pes) < 14 or pes[:3] != b"\x00\x00\x01" or not pes[7] & 0x80:
        return None
    pos = 14 if pes[7] & 0x40 else 9
    field = pes[pos:pos + 5]
    if len(field) < 5:
        return None
    return ((field[0] >> 1 & 7) << 30 | field[1] << 22 | (field[2] >> 1) << 15
            | field[3] << 7 | field[4] >> 1)


def analyze_transport(path: Path) -> TransportReport:
    """Inspects raw MPEG-TS packets for continuity, PCR, PES timing, and muxrate.

    What it proves: packet-level health across non-null PIDs (no lost/corrupted
    packets, monotonic PCR, PES timestamps at or after the preceding PCR, and
    average byte rate measured between first and last PCR).
    Units: `max_pcr_gap_ms` in ms; `muxrate_kbps` in kbps; `null_ratio` in 0..1.
    Tolerance: zero continuity errors, zero PCR regressions, and zero late PES
    packets are enforced by callers (`checks.check_transport`).
    Blind spots: locks on only two 0x47 bytes 188 bytes apart; skips timed PES
    packets arriving before the first PCR; checks average muxrate rather than
    instantaneous burstiness; cannot inspect elementary-stream contents, audio
    levels, or A/V lip sync. Raises `StopIteration`, `IndexError`, `ValueError`,
    or `ZeroDivisionError` if sync bytes, two PCRs, or positive elapsed PCR
    time are missing.
    """
    data = path.read_bytes()
    start = next(i for i in range(PACKET) if data[i] == 0x47 and data[i + PACKET] == 0x47)
    last_packets: dict[int, bytes] = {}
    late = timed = 0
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
        stamp = decode_time(packet)
        if stamp is not None and pcrs:
            timed += 1
            late += (stamp * 300 - pcrs[-1][1]) % PCR_CYCLE > PCR_CYCLE // 2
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
        packets=count, late_pes=late, timed_pes=timed,
        continuity_errors=errors,
        max_pcr_gap_ms=max(gaps) / (PCR_HZ / 1000),
        pcr_regressions=regressions,
        muxrate_kbps=span_bits / (elapsed / PCR_HZ) / 1000,
        null_ratio=nulls / count,
    )


def _shift_stamp(field: bytes, ticks: int) -> bytes:
    """Moves a 5-byte PTS or DTS field, keeping its marker bits."""
    value = (field[0] >> 1 & 7) << 30 | field[1] << 22 | (field[2] >> 1) << 15 | field[3] << 7 | field[4] >> 1
    value = (value + ticks) % PTS_CYCLE
    return bytes([field[0] & 0xF1 | (value >> 30) << 1, value >> 22 & 0xFF, (value >> 15 & 0x7F) << 1 | 1,
                  value >> 7 & 0xFF, (value & 0x7F) << 1 | 1])


def shift_timestamps(data: bytes, ticks: int) -> bytes:
    """Moves every PCR, PTS, and DTS by `ticks` of 90 kHz, wrapping at 33 bits as a real muxer does."""
    out = bytearray(data)
    for start in range(0, len(out) - 187, 188):
        control = out[start + 3]
        payload = start + 4
        if control & 0x20:
            length = out[start + 4]
            if length and out[start + 5] & 0x10:
                at = start + 6
                base = (int.from_bytes(out[at:at + 4], "big") << 1 | out[at + 4] >> 7) + ticks
                base %= PTS_CYCLE
                out[at:at + 4] = (base >> 1).to_bytes(4, "big")
                out[at + 4] = (base & 1) << 7 | out[at + 4] & 0x7F
            payload += 1 + length
        starts_pes = out[start + 1] & 0x40 and control & 0x10 and out[payload:payload + 3] == b"\x00\x00\x01"
        if not starts_pes:
            continue
        flags = out[payload + 7] >> 6
        for index in range({2: 1, 3: 2}.get(flags, 0)):
            at = payload + 9 + 5 * index
            out[at:at + 5] = _shift_stamp(bytes(out[at:at + 5]), ticks)
    return bytes(out)


def stray_picture(data: bytes, after_pictures: int, lead_s: float) -> bytes:
    """Dates one picture `lead_s` too far ahead, as a faulty encoder or a bit error does."""
    out = bytearray(data)
    seen = 0
    for start in range(0, len(out) - PACKET + 1, PACKET):
        payload = start + 4 + (1 + out[start + 4] if out[start + 3] & 0x20 else 0)
        if not out[start + 1] & 0x40 or out[payload:payload + 4] != b"\0\0\1\xe0":
            continue
        seen += 1
        if seen <= after_pictures:
            continue
        for index in range({2: 1, 3: 2}.get(out[payload + 7] >> 6, 0)):
            at = payload + 9 + 5 * index
            out[at:at + 5] = _shift_stamp(bytes(out[at:at + 5]), round(lead_s * 90_000))
        return bytes(out)
    raise ValueError("no picture to change")


def _pid(packet: bytes) -> int:
    """Returns the 13-bit Packet Identifier (PID) of a 188-byte TS packet."""
    return (packet[1] & 0x1F) << 8 | packet[2]


def _is_sound(packet: bytes) -> bool:
    """Returns True if `packet` starts an MPEG audio PES packet (stream IDs 0xC0..0xDF).

    Does not match `0xBD` (`private_stream_1`, e.g., AC-3).
    """
    header = 4 + (1 + packet[4] if packet[3] & 0x20 else 0)
    return bool(packet[1] & 0x40) and packet[header:header + 3] == b"\0\0\1" and 0xC0 <= packet[header + 3] < 0xE0


def stall_sound_track(data: bytes, index: int, every_s: float, stall_s: float) -> bytes:
    """Holds one sound track back for `stall_s` out of every `every_s`, and then sends it all at once."""
    packets = [data[at:at + PACKET] for at in range(0, len(data) - PACKET + 1, PACKET)]
    ids = [(packet[1] & 0x1F) << 8 | packet[2] for packet in packets]
    track = sorted({pid for pid, packet in zip(ids, packets) if _is_sound(packet)})[index]
    null = b"\x47\x1f\xff\x10" + b"\xff" * (PACKET - 4)
    out: list[bytes] = []
    held: list[bytes] = []
    first = None
    is_held = False
    for pid, packet in zip(ids, packets):
        pcr = _pcr(packet)
        if pcr is not None:
            first = pcr if first is None else first
            is_held = (pcr - first) % PCR_CYCLE / PCR_HZ % every_s >= every_s - stall_s
        if not is_held:
            out += held
            held = []
        if pid == track and is_held:
            held.append(packet)
            packet = null
        out.append(packet)
    return b"".join([*out, *held])


def drop_sound(data: bytes, start_s: float, end_s: float, index: int | None = None, keep_every_s: float | None = None) -> bytes:
    """Removes one sound track, or all of them, for a while. The program map goes on announcing them.

    With `keep_every_s` one packet of sound still gets through at that interval. The packets that stay are
    numbered without a gap, so that the receiver does not discard them.
    """
    out = bytearray(data)
    starts = range(0, len(out) - PACKET + 1, PACKET)
    tracks = sorted({_pid(out[at:at + PACKET]) for at in starts if _is_sound(out[at:at + PACKET])})
    chosen = set(tracks if index is None else tracks[index:index + 1])
    counters = dict.fromkeys(chosen, 0)
    is_kept = dict.fromkeys(chosen, True)
    next_kept_s = dict.fromkeys(chosen, start_s)
    first, now_s = None, 0.0
    for at in starts:
        packet = bytes(out[at:at + PACKET])
        pcr = _pcr(packet)
        if pcr is not None:
            first = pcr if first is None else first
            now_s = (pcr - first) % PCR_CYCLE / PCR_HZ
        pid = _pid(packet)
        if pid not in chosen:
            continue
        if packet[1] & 0x40:
            is_due = keep_every_s is not None and now_s >= next_kept_s[pid]
            is_kept[pid] = not start_s <= now_s < end_s or is_due
            if is_due:
                next_kept_s[pid] = now_s + keep_every_s
        if not is_kept[pid]:
            out[at:at + PACKET] = b"\x47\x1f\xff\x10" + b"\xff" * (PACKET - 4)
            continue
        out[at + 3] = packet[3] & 0xF0 | counters[pid]
        counters[pid] = (counters[pid] + (packet[3] >> 4 & 1)) % 16
    return bytes(out)


# Maximum number of trailing reordered frames dropped when sorting PTS on recomputed-DTS captures.
REORDERED_PICTURES: Final[int] = 4


@dataclass(frozen=True)
class TimelineReport:
    """Per-stream timestamp continuity summary returned by `analyze_timeline`."""

    packets: int
    timestamps: tuple[float, ...]
    duration_s: float
    max_gap_ms: float
    non_monotonic_dts: int


def aligned_audio(reference: tuple[float, ...], track: tuple[float, ...]) -> bool:
    """One AAC packet may be missing at either end, never in the middle.

    A live capture can stop partway through multiplexing the last group of packets, and a destination
    can open on a keyframe that arrives partway through the first one. Both can happen to one capture.

    What it proves: allowing at most one missing packet at the start of either
    `reference` or `track`, every remaining paired timestamp matches within
    `REMUX_ROUNDING_S` (1 ms) with at most one extra trailing packet.
    Unit: s. Tolerance: `REMUX_ROUNDING_S` (1 ms).
    Blind spots: because either sequence may drop its first element, a constant
    1-packet shift (e.g. `(1.0, 2.0, 3.0)` vs `(2.0, 3.0, 4.0)`) returns `True`;
    also compares container timestamps only, not decoded audio content, channel
    order, or phase inside a packet.
    """
    starts = ((reference, track), (reference[1:], track), (reference, track[1:]))
    return any(_same_until_the_last(a, b) for a, b in starts)


def _same_until_the_last(a: tuple[float, ...], b: tuple[float, ...]) -> bool:
    """Returns True if `a` and `b` match within `REMUX_ROUNDING_S` with at most one trailing extra packet."""
    shared = min(len(a), len(b))
    return shared > 0 and abs(len(a) - len(b)) <= 1 and all(abs(x - y) <= REMUX_ROUNDING_S for x, y in zip(a, b))


def analyze_timeline(path: Path, selector: str, is_dts_recomputed: bool = False) -> TimelineReport:
    """Checks packet timestamp monotonicity and max step within one stream via `ffprobe`.

    DTS (not PTS) must increase strictly: PTS legitimately reorders with B-frames.
    When the recorder made up the DTS, the pictures count in the order they are shown.

    What it proves: the selected stream (`selector`, e.g. `"v:0"` or `"a:0"`)
    has no backward steps and no step larger than `max_gap_ms`.
    Units: `timestamps` and `duration_s` in s; `max_gap_ms` in ms.
    Tolerance: callers compare `non_monotonic_dts == 0` and `max_gap_ms` against
    the nominal frame period plus `FLV_ROUNDING_MS` (1 ms).
    Blind spots: ignores packets without `pts_time`; ignores DTS ordering when
    `is_dts_recomputed=True` and drops the final `REORDERED_PICTURES` (4)
    sorted timestamps; cannot detect constant offset between streams, missing
    content at the start/end, or corrupt payloads. Raises `ValueError` if fewer
    than two timed packets exist, or `subprocess.SubprocessError` on `ffprobe`
    failure or 60 s timeout.
    """
    command = ["ffprobe", "-v", "error", "-select_streams", selector, "-show_entries",
               "packet=pts_time,dts_time", "-of", "json", str(path)]
    output = subprocess.run(command, capture_output=True, text=True, timeout=60, check=True).stdout
    packets = json.loads(output)["packets"]
    times = [float(p.get("dts_time", p.get("pts_time"))) for p in packets if "pts_time" in p]
    if is_dts_recomputed:
        # The recording may end between a picture and the B-frames shown before it.
        times = sorted(float(p["pts_time"]) for p in packets if "pts_time" in p)[:-REORDERED_PICTURES]
    wrap = PTS_CYCLE / 90_000
    deltas = []
    for previous, current in zip(times, times[1:]):
        delta = current - previous
        deltas.append(delta + wrap if delta < -wrap / 2 else delta)
    return TimelineReport(
        packets=len(times), timestamps=tuple(times),
        duration_s=sum(deltas),
        max_gap_ms=max(deltas) * 1000,
        non_monotonic_dts=sum(1 for d in deltas if d <= 0),
    )
