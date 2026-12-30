"""Unit tests for `tests/e2e/transport.py`.

Builds minimal synthetic 188-byte MPEG-TS packets in memory and verifies that
continuity errors, PCR regressions, duplicate tolerance, 33-bit wrap shifting,
audio track dropping, PES DTS-vs-PCR checks, and cross-track alignment work.
"""
from pathlib import Path

from transport import _shift_stamp, aligned_audio, analyze_transport, drop_sound, shift_timestamps

# Default MPEG-TS video PID used when building synthetic test packets.
PID = 0x100


def ts_packet(counter: int, pcr_ms: int | None = None, fill: int = 0) -> bytes:
    """Builds one 188-byte TS packet on `PID`, optionally carrying a PCR base at `pcr_ms` ms."""
    if pcr_ms is None:
        return bytes([0x47, PID >> 8, PID & 0xFF, 0x10 | counter % 16]) + bytes([fill]) * 184
    base = pcr_ms * 90
    # `| 0x7E` sets the 6 reserved bits in the PCR field (ISO 13818-1).
    pcr = bytes([base >> 25 & 0xFF, base >> 17 & 0xFF, base >> 9 & 0xFF, base >> 1 & 0xFF, (base & 1) << 7 | 0x7E, 0])
    header = bytes([0x47, PID >> 8, PID & 0xFF, 0x30 | counter % 16, 7, 0x10])
    return header + pcr + bytes([fill]) * 176


def write(tmp_path: Path, packets: list[bytes]) -> Path:
    """Concatenates raw TS byte chunks into `tmp_path/capture.ts` and returns its path."""
    path = tmp_path / "capture.ts"
    path.write_bytes(b"".join(packets))
    return path


def test_accepts_clean_stream_and_measures_muxrate(tmp_path: Path) -> None:
    report = analyze_transport(write(tmp_path, [ts_packet(n, pcr_ms=n * 20) for n in range(20)]))
    assert report.continuity_errors == 0
    assert report.pcr_regressions == 0
    assert report.max_pcr_gap_ms == 20
    assert abs(report.muxrate_kbps - 188 * 8 / 20) < 0.01


def test_detects_lost_packet_and_backward_clock(tmp_path: Path) -> None:
    packets = [ts_packet(0, 0), ts_packet(1, 20), ts_packet(3, 40), ts_packet(4, 10), ts_packet(5, 30)]
    report = analyze_transport(write(tmp_path, packets))
    assert report.continuity_errors == 1
    assert report.pcr_regressions == 1


def test_tolerates_only_identical_duplicates(tmp_path: Path) -> None:
    same = [ts_packet(0, 0), ts_packet(1), ts_packet(1), ts_packet(2, 20)]
    different = [ts_packet(0, 0), ts_packet(1), ts_packet(1, fill=1), ts_packet(2, 20)]
    assert analyze_transport(write(tmp_path, same)).continuity_errors == 0
    assert analyze_transport(write(tmp_path, different)).continuity_errors == 1


def test_shift_moves_the_clock_across_the_33_bit_wrap(tmp_path: Path) -> None:
    packets = [ts_packet(n, pcr_ms=n * 20) for n in range(10)]
    shifted = shift_timestamps(b"".join(packets), 2**33 - 100 * 90)
    report = analyze_transport(write(tmp_path, [shifted]))
    assert report.continuity_errors == 0
    assert report.pcr_regressions == 0
    assert round(report.max_pcr_gap_ms) == 20
    assert shift_timestamps(shifted, 100 * 90) == b"".join(packets)


def test_drops_one_track_for_a_while_and_numbers_what_stays_without_a_gap(tmp_path: Path) -> None:
    def sound(pid: int, counter: int) -> bytes:
        header = bytes([0x47, 0x40 | pid >> 8, pid & 0xFF, 0x10 | counter % 16])
        return header + b"\0\0\1\xc0" + bytes(180)
    data = b"".join(ts_packet(n, pcr_ms=n * 100) + sound(0x101, n) + sound(0x102, n) for n in range(20))
    packets = [data[at:at + 188] for at in range(0, len(data), 188)]
    for keep_every_s, expected in ((None, 15), (0.25, 17)):
        dropped = drop_sound(data, start_s=0.5, end_s=1.0, index=1, keep_every_s=keep_every_s)
        kept = [dropped[at:at + 188] for at in range(0, len(dropped), 188)]
        assert [p for p in kept if p[2] == 0x01] == [p for p in packets if p[2] == 0x01]
        assert sum(p[2] == 0x02 for p in kept) == expected
        assert analyze_transport(write(tmp_path, [dropped])).continuity_errors == 0


def test_uses_dts_when_present_and_handles_wrap(tmp_path: Path) -> None:
    def sample(dts: int) -> bytes:
        packet = bytearray(ts_packet(1))
        packet[1] |= 0x40
        packet[4:13] = bytes.fromhex("000001e0000080c00a")
        packet[13:18] = _shift_stamp(bytes.fromhex("3100010001"), 4000)
        packet[18:23] = _shift_stamp(bytes.fromhex("1100010001"), dts)
        return bytes(packet)

    for stamp, expected in [(899, 1), (900, 0), (901, 0)]:
        raw = ts_packet(0, 10) + sample(stamp) + ts_packet(2, 30)
        for shift in [0, 2**33 - 905]:
            report = analyze_transport(write(tmp_path, [shift_timestamps(raw, shift)]))
            assert (report.late_pes, report.timed_pes) == (expected, 1)


def test_checks_every_shared_timestamp_and_only_permits_incomplete_groups_at_the_ends() -> None:
    reference = (1.0, 2.0, 3.0)
    assert aligned_audio(reference, reference[:-1])
    assert aligned_audio(reference[:-1], reference)
    assert aligned_audio(reference, reference[1:])
    assert aligned_audio(reference, (2.0, 3.0, 4.0))
    assert aligned_audio((1.0, 2.0, 3.0, 4.0), (2.0, 3.0))
    assert not aligned_audio(reference, (3.0, 4.0, 5.0))
    assert not aligned_audio((1.0, 2.0, 3.0, 4.0), (1.0, 2.0, 4.0))
    assert not aligned_audio(reference, (1.0, 3.0))
    assert not aligned_audio(reference, (1.0,))
    assert not aligned_audio((), ())
    assert aligned_audio(reference, (1.00001, 2.0, 2.99999))
    assert not aligned_audio(reference, (1.0, 2.0213, 3.0213))


def test_shift_keeps_the_marker_bits_of_a_pts() -> None:
    zero = bytes([0x21, 0, 1, 0, 1])
    assert _shift_stamp(zero, 2**33 - 1) == bytes([0x2F, 0xFF, 0xFF, 0xFF, 0xFF])
    assert _shift_stamp(_shift_stamp(zero, 12_345), -12_345) == zero
