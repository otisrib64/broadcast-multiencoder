"""The transport analyzer must catch what it claims to catch."""
from pathlib import Path

from transport import analyze_transport

PID = 0x100


def ts_packet(counter: int, pcr_ms: int | None = None, fill: int = 0) -> bytes:
    if pcr_ms is None:
        return bytes([0x47, PID >> 8, PID & 0xFF, 0x10 | counter % 16]) + bytes([fill]) * 184
    base = pcr_ms * 90
    pcr = bytes([base >> 25 & 0xFF, base >> 17 & 0xFF, base >> 9 & 0xFF, base >> 1 & 0xFF, (base & 1) << 7 | 0x7E, 0])
    header = bytes([0x47, PID >> 8, PID & 0xFF, 0x30 | counter % 16, 7, 0x10])
    return header + pcr + bytes([fill]) * 176


def write(tmp_path: Path, packets: list[bytes]) -> Path:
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
