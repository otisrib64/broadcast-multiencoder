#!/usr/bin/env python3
"""Analyze discrete audio channel identity, routing, and gain via FFT tones.

Probes all audio tracks in a media file with ffprobe, verifies track and channel counts
against an `expected.json` spec, decodes each track to float32 PCM, and measures every
prime test tone from channels.py. Reports loss, swap, unwanted sum, or gain out of range.
"""
from __future__ import annotations

import argparse
import json
import math
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Final, Literal, cast

import numpy as np
from numpy.typing import NDArray

from channels import CHANNEL_FREQUENCIES_HZ

# Subprocess timeouts (s) for ffprobe and ffmpeg.
FFPROBE_TIMEOUT_SECONDS: Final[float] = 30.0
FFMPEG_TIMEOUT_SECONDS: Final[float] = 120.0
# Seconds skipped from the start of each track to avoid startup transients and priming.
INITIAL_SKIP_SECONDS: Final[float] = 0.5
# Maximum steady-state window length analyzed per track (s).
ANALYSIS_DURATION_SECONDS: Final[float] = 4.0
# Minimum steady-state audio required after INITIAL_SKIP_SECONDS (s).
MIN_ANALYSIS_SECONDS: Final[float] = 0.25
# Zero-padding factor applied to the Hann-windowed FFT to interpolate between bins
# (reduces scalloping loss without increasing true frequency resolution).
FFT_ZERO_PADDING: Final[int] = 4
# Lower clamp (dBFS) for zero or negligible spectral amplitude.
FLOOR_DBFS: Final[float] = -200.0

# Classification labels assigned per channel; any issue marks the channel failed.
Issue = Literal["swap", "unwanted sum", "loss", "gain out of range"]


class InputError(Exception):
    """Raised on invalid `expected.json` content or report write errors (and JSON shape checks)."""
    pass


class MediaError(Exception):
    """Raised on ffprobe/ffmpeg failure, invalid track metadata, or too-short audio."""
    pass


@dataclass(frozen=True)
class ExpectedContribution:
    """One expected sine tone (`freq_hz` in Hz) and its target level (`gain_db` in dBFS)."""
    freq_hz: int
    gain_db: float


@dataclass(frozen=True)
class ExpectedChannel:
    """Expected label and non-empty list of tone contributions for one channel position."""
    name: str
    contributions: tuple[ExpectedContribution, ...]


@dataclass(frozen=True)
class ExpectedTrack:
    """Expected channels for a zero-based audio track index."""
    index: int
    channels: tuple[ExpectedChannel, ...]


@dataclass(frozen=True)
class Expected:
    """Top-level parsed `expected.json` topology and tone specification."""
    tracks: tuple[ExpectedTrack, ...]


@dataclass(frozen=True)
class MediaTrack:
    """Audio stream metadata returned by ffprobe (`audio_index` is 0-based among audio streams)."""
    audio_index: int
    stream_index: int
    codec: str
    channels: int
    sample_rate: int


@dataclass(frozen=True)
class TrackSamples:
    """Decoded interleaved float32 PCM array shaped `(samples, channels)` for one track."""
    index: int
    codec: str
    sample_rate: int
    values: NDArray[np.float32]


@dataclass(frozen=True)
class FrequencyLevel:
    """Measured peak level (`level_dbfs` in dBFS) around one frequency bin (`freq_hz` in Hz)."""
    freq_hz: int
    level_dbfs: float


@dataclass(frozen=True)
class ChannelMeasurement:
    """Raw spectral measurements and gain tolerance (dB) for one channel before classification."""
    track_index: int
    channel_index: int
    name: str
    contributions: tuple[ExpectedContribution, ...]
    levels: tuple[FrequencyLevel, ...]
    tolerance_db: float


@dataclass(frozen=True)
class ChannelResult:
    """Final pass/fail verdict and detected issues for one channel."""
    track_index: int
    channel_index: int
    name: str
    levels: tuple[FrequencyLevel, ...]
    issues: tuple[Issue, ...]

    @property
    def ok(self) -> bool:
        """True when no routing, loss, summing, or gain issues were found."""
        return not self.issues

    @property
    def verdict(self) -> str:
        """Human-readable status string (`"OK"` or comma-separated issues)."""
        return "OK" if self.ok else ", ".join(self.issues)


def require_object(value: object, context: str) -> Mapping[str, object]:
    if not isinstance(value, dict):
        raise InputError(f"{context}: expected JSON object")
    return cast(Mapping[str, object], value)


def require_list(value: object, context: str) -> Sequence[object]:
    if not isinstance(value, list):
        raise InputError(f"{context}: expected JSON list")
    return cast(Sequence[object], value)


def require_text(value: object, context: str) -> str:
    if not isinstance(value, str) or not value:
        raise InputError(f"{context}: expected non-empty string")
    return value


def require_int(value: object, context: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise InputError(f"{context}: expected integer")
    return value


def require_number(value: object, context: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise InputError(f"{context}: expected number")
    number = float(value)
    if not math.isfinite(number):
        raise InputError(f"{context}: expected finite number")
    return number


def read_field(obj: Mapping[str, object], field: str, context: str) -> object:
    if field not in obj:
        raise InputError(f"{context}: missing field: {field}")
    return obj[field]


def parse_contribution(value: object, context: str) -> ExpectedContribution:
    obj = require_object(value, context)
    frequency = require_int(read_field(obj, "freq_hz", context), f"{context}.freq_hz")
    gain = require_number(read_field(obj, "gain_db", context), f"{context}.gain_db")
    if frequency <= 0:
        raise InputError(f"{context}.freq_hz: must be greater than zero")
    return ExpectedContribution(frequency, gain)


def parse_channel(value: object, context: str) -> ExpectedChannel:
    obj = require_object(value, context)
    name = require_text(read_field(obj, "name", context), f"{context}.name")
    values = require_list(read_field(obj, "contributions", context), f"{context}.contributions")
    contributions = tuple(
        parse_contribution(item, f"{context}.contributions[{index}]")
        for index, item in enumerate(values)
    )
    if not contributions:
        raise InputError(f"{context}.contributions: must contain at least one tone")
    return ExpectedChannel(name, contributions)


def parse_track(value: object, context: str) -> ExpectedTrack:
    obj = require_object(value, context)
    index = require_int(read_field(obj, "index", context), f"{context}.index")
    values = require_list(read_field(obj, "channels", context), f"{context}.channels")
    channels = tuple(parse_channel(item, f"{context}.channels[{i}]") for i, item in enumerate(values))
    if index < 0 or not channels:
        raise InputError(f"{context}: index must be non-negative and channels must not be empty")
    return ExpectedTrack(index, channels)


def parse_expected(value: object) -> Expected:
    root = require_object(value, "expected.json")
    values = require_list(read_field(root, "tracks", "expected.json"), "expected.json.tracks")
    tracks = tuple(parse_track(item, f"tracks[{i}]") for i, item in enumerate(values))
    indices = tuple(track.index for track in tracks)
    if not tracks:
        raise InputError("expected.json.tracks: must not be empty")
    if len(set(indices)) != len(indices):
        raise InputError("expected.json.tracks: duplicate track indices")
    return Expected(tracks)


def load_expected(path: Path) -> Expected:
    """Read and validate an `expected.json` file; raises InputError on IO or schema errors."""
    try:
        content = path.read_text(encoding="utf-8")
        value: object = json.loads(content)
    except OSError as error:
        raise InputError(f"read expected.json {path}: {error}") from error
    except json.JSONDecodeError as error:
        raise InputError(f"parse expected.json {path}: {error}") from error
    return parse_expected(value)


def run_ffprobe(path: Path) -> object:
    """Run ffprobe `-show_streams -of json` on `path` and return the decoded JSON object."""
    command = ["ffprobe", "-v", "error", "-show_streams", "-of", "json", str(path)]
    try:
        process = subprocess.run(
            command,
            capture_output=True,
            text=True,
            timeout=FFPROBE_TIMEOUT_SECONDS,
            check=False,
        )
    except FileNotFoundError as error:
        raise MediaError("probe media: ffprobe not found") from error
    except subprocess.TimeoutExpired as error:
        raise MediaError(f"probe media: timeout after {FFPROBE_TIMEOUT_SECONDS:.0f}s") from error
    if process.returncode != 0:
        detail = process.stderr.strip() or f"exit code {process.returncode}"
        raise MediaError(f"probe media: {detail}")
    try:
        result: object = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise MediaError(f"probe media: invalid JSON response: {error}") from error
    return result


def parse_sample_rate(value: object, context: str) -> int:
    if isinstance(value, int) and not isinstance(value, bool):
        sample_rate = value
    elif isinstance(value, str) and value.isdigit():
        sample_rate = int(value)
    else:
        raise MediaError(f"{context}: missing or invalid sample_rate")
    if sample_rate <= 0:
        raise MediaError(f"{context}: sample_rate must be greater than zero")
    return sample_rate


def list_audio_tracks(value: object) -> tuple[MediaTrack, ...]:
    root = require_object(value, "ffprobe")
    streams = require_list(read_field(root, "streams", "ffprobe"), "ffprobe.streams")
    tracks: list[MediaTrack] = []
    for raw_stream in streams:
        stream = require_object(raw_stream, "ffprobe.stream")
        if stream.get("codec_type") != "audio":
            continue
        context = f"ffprobe audio track {len(tracks)}"
        tracks.append(parse_media_track(stream, len(tracks), context))
    return tuple(tracks)


def parse_media_track(
    stream: Mapping[str, object],
    audio_index: int,
    context: str,
) -> MediaTrack:
    stream_index = require_int(read_field(stream, "index", context), f"{context}.index")
    codec = require_text(read_field(stream, "codec_name", context), f"{context}.codec_name")
    channels = require_int(read_field(stream, "channels", context), f"{context}.channels")
    sample_rate = parse_sample_rate(stream.get("sample_rate"), context)
    if channels <= 0:
        raise MediaError(f"{context}: channels must be greater than zero")
    return MediaTrack(audio_index, stream_index, codec, channels, sample_rate)


def validate_topology(
    media_tracks: Sequence[MediaTrack],
    expected: Expected,
) -> tuple[str, ...]:
    """Compare probed audio track and channel counts against `expected`.

    Returns human-readable failure descriptions, or an empty tuple when topology matches.
    """
    issues: list[str] = []
    if len(media_tracks) != len(expected.tracks):
        issues.append(
            f"track count: expected {len(expected.tracks)}, found {len(media_tracks)}"
        )
    for track in expected.tracks:
        if track.index >= len(media_tracks):
            issues.append(f"track {track.index}: missing")
            continue
        found = media_tracks[track.index].channels
        if found != len(track.channels):
            issues.append(
                f"track {track.index}: expected {len(track.channels)} channels, found {found}"
            )
    return tuple(issues)


def decode_track(path: Path, track: MediaTrack) -> TrackSamples:
    """Decode one audio stream to interleaved little-endian float32 PCM via FFmpeg.

    Raises MediaError on missing binary, timeout, non-zero exit, or incomplete frames.
    """
    command = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "error",
        "-i",
        str(path),
        "-map",
        f"0:a:{track.audio_index}",
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-ac",
        str(track.channels),
        "-",
    ]
    try:
        process = subprocess.run(
            command,
            capture_output=True,
            timeout=FFMPEG_TIMEOUT_SECONDS,
            check=False,
        )
    except FileNotFoundError as error:
        raise MediaError(f"decode track {track.audio_index}: ffmpeg not found") from error
    except subprocess.TimeoutExpired as error:
        raise MediaError(
            f"decode track {track.audio_index}: timeout after {FFMPEG_TIMEOUT_SECONDS:.0f}s"
        ) from error
    if process.returncode != 0:
        detail = process.stderr.decode("utf-8", errors="replace").strip()
        raise MediaError(f"decode track {track.audio_index}: {detail}")
    return bytes_to_samples(process.stdout, track)


def bytes_to_samples(content: bytes, track: MediaTrack) -> TrackSamples:
    bytes_per_frame = np.dtype("<f4").itemsize * track.channels
    if not content or len(content) % bytes_per_frame != 0:
        raise MediaError(
            f"decode track {track.audio_index}: empty PCM output or incomplete frame"
        )
    values = np.frombuffer(content, dtype="<f4").reshape(-1, track.channels)
    return TrackSamples(track.audio_index, track.codec, track.sample_rate, values)


def identification_frequencies(expected: Expected) -> tuple[int, ...]:
    """Every tone of the test signal, not only the expected ones: a channel that leaks must show."""
    frequencies = set(CHANNEL_FREQUENCIES_HZ) | {
        contribution.freq_hz
        for track in expected.tracks
        for channel in track.channels
        for contribution in channel.contributions
    }
    return tuple(sorted(frequencies))


def select_steady_segment(
    values: NDArray[np.float32],
    sample_rate: int,
) -> NDArray[np.float32]:
    """Slice up to ANALYSIS_DURATION_SECONDS after INITIAL_SKIP_SECONDS.

    Raises MediaError if less than MIN_ANALYSIS_SECONDS remains.
    """
    start = round(INITIAL_SKIP_SECONDS * sample_rate)
    count = round(ANALYSIS_DURATION_SECONDS * sample_rate)
    end = min(values.shape[0], start + count)
    minimum = round(MIN_ANALYSIS_SECONDS * sample_rate)
    if end - start < minimum:
        raise MediaError(
            f"analyze audio: less than {MIN_ANALYSIS_SECONDS:.2f}s remaining after initial skip"
        )
    return values[start:end]


def measure_frequency_levels(
    signal: NDArray[np.float32],
    sample_rate: int,
    frequencies_hz: Sequence[int],
) -> tuple[FrequencyLevel, ...]:
    """Measure peak amplitude (dBFS) near each target frequency using a Hann-windowed FFT.

    Searches ±`2 * sample_rate / signal.size` Hz around each tone (±0.5 Hz for a 4 s window)
    to cover the Hann main lobe. Blind spot: pitch shifts larger than that radius (such as
    clock-recovery catch-up up to 0.25%) can shift a valid tone outside the search band.
    """
    window = np.hanning(signal.size)
    fft_size = signal.size * FFT_ZERO_PADDING
    spectrum = np.fft.rfft(signal * window, n=fft_size)
    amplitudes = 2.0 * np.abs(spectrum) / window.sum()
    bins_hz = np.fft.rfftfreq(fft_size, d=1.0 / sample_rate)
    radius_hz = 2.0 * sample_rate / signal.size
    return tuple(
        FrequencyLevel(frequency, measure_bin(amplitudes, bins_hz, frequency, radius_hz))
        for frequency in frequencies_hz
    )


def measure_bin(
    amplitudes: NDArray[np.float64],
    bins_hz: NDArray[np.float64],
    frequency_hz: int,
    radius_hz: float,
) -> float:
    candidates = amplitudes[np.abs(bins_hz - frequency_hz) <= radius_hz]
    amplitude = float(candidates.max(initial=0.0))
    if amplitude <= 0.0:
        return FLOOR_DBFS
    return max(20.0 * math.log10(amplitude), FLOOR_DBFS)


def track_tolerance(codec: str, configured_tolerance: float | None) -> float:
    """Return allowed gain error (dB): explicit override, else 1.0 dB (AAC) or 0.5 dB."""
    if configured_tolerance is not None:
        return configured_tolerance
    return 1.0 if codec.casefold() == "aac" else 0.5


def measure_track(
    samples: TrackSamples,
    expected: ExpectedTrack,
    frequencies_hz: Sequence[int],
    tolerance_db: float | None,
) -> tuple[ChannelMeasurement, ...]:
    segment = select_steady_segment(samples.values, samples.sample_rate)
    tolerance = track_tolerance(samples.codec, tolerance_db)
    return tuple(
        ChannelMeasurement(
            expected.index,
            index,
            channel.name,
            channel.contributions,
            measure_frequency_levels(segment[:, index], samples.sample_rate, frequencies_hz),
            tolerance,
        )
        for index, channel in enumerate(expected.channels)
    )


def level_map(measurement: ChannelMeasurement) -> dict[int, float]:
    return {level.freq_hz: level.level_dbfs for level in measurement.levels}


def present_locations(
    measurements: Sequence[ChannelMeasurement],
    leakage_db: float,
) -> dict[int, set[tuple[int, int]]]:
    present: dict[int, set[tuple[int, int]]] = {}
    for measurement in measurements:
        location = (measurement.track_index, measurement.channel_index)
        for level in measurement.levels:
            if level.level_dbfs >= leakage_db:
                present.setdefault(level.freq_hz, set()).add(location)
    return present


def classify_measurement(
    measurement: ChannelMeasurement,
    present: Mapping[int, set[tuple[int, int]]],
    leakage_db: float,
) -> ChannelResult:
    """Classify one channel as OK, loss, swap, unwanted sum, and/or gain out of range.

    Blind spot: `was_swapped` becomes True whenever an expected tone missing here is detected
    on another channel (including if another channel carries a copy of it). When `was_swapped`
    is True, both `"loss"` (if any tone is detected here) and `"unwanted sum"` are suppressed,
    even if an extra tone is also mixed into this channel.
    """
    levels = level_map(measurement)
    expected = {item.freq_hz: item.gain_db for item in measurement.contributions}
    detected = {freq for freq, level in levels.items() if level >= leakage_db}
    missing = {freq for freq in expected if levels[freq] < leakage_db}
    location = (measurement.track_index, measurement.channel_index)
    was_swapped = any(present.get(freq, set()) - {location} for freq in missing)

    issues: list[Issue] = []
    if not detected or (missing and not was_swapped):
        issues.append("loss")
    if was_swapped:
        issues.append("swap")
    if detected - expected.keys() and not was_swapped:
        issues.append("unwanted sum")
    if is_gain_out_of_range(measurement, levels, leakage_db):
        issues.append("gain out of range")
    return ChannelResult(
        measurement.track_index,
        measurement.channel_index,
        measurement.name,
        measurement.levels,
        tuple(issues),
    )


def is_gain_out_of_range(
    measurement: ChannelMeasurement,
    levels: Mapping[int, float],
    leakage_db: float,
) -> bool:
    return any(
        levels[item.freq_hz] >= leakage_db
        and abs(levels[item.freq_hz] - item.gain_db) > measurement.tolerance_db
        for item in measurement.contributions
    )


def analyze_samples(
    tracks: Sequence[TrackSamples],
    expected: Expected,
    tolerance_db: float | None = None,
    leakage_db: float = -60.0,
) -> tuple[ChannelResult, ...]:
    """Measure and classify every expected channel against all identification tones.

    Proves: each output channel carries exactly its expected prime tone(s) within gain
    tolerance and leaks no other test tone at or above `leakage_db` (dBFS).
    Unit: Hz and dBFS; tolerance: 1.0 dB (AAC) or 0.5 dB (other codecs) unless overridden;
    default leakage floor -60.0 dBFS.
    Blind spots: inspects only one steady window (up to 4 s after 0.5 s skip), so transient
    dropouts, late swaps, or silence outside that window are unseen; does not detect phase
    inversion or non-test-tone noise outside the checked frequency bins.
    """
    by_index = {track.index: track for track in tracks}
    frequencies = identification_frequencies(expected)
    measurements = tuple(
        measurement
        for expected_track in expected.tracks
        for measurement in measure_track(
            by_index[expected_track.index],
            expected_track,
            frequencies,
            tolerance_db,
        )
    )
    present = present_locations(measurements, leakage_db)
    return tuple(classify_measurement(item, present, leakage_db) for item in measurements)


def format_detected(result: ChannelResult, leakage_db: float) -> tuple[str, str]:
    detected = tuple(level for level in result.levels if level.level_dbfs >= leakage_db)
    if not detected:
        return "—", "—"
    frequencies = ", ".join(f"{item.freq_hz} Hz" for item in detected)
    levels = ", ".join(f"{item.level_dbfs:.1f} dBFS" for item in detected)
    return frequencies, levels


def format_table(results: Sequence[ChannelResult], leakage_db: float) -> str:
    headers = ("Track", "Channel", "Detected frequencies", "Level", "Verdict")
    rows = []
    for result in results:
        frequencies, levels = format_detected(result, leakage_db)
        rows.append(
            (
                str(result.track_index),
                result.name,
                frequencies,
                levels,
                result.verdict,
            )
        )
    widths = tuple(
        max(len(headers[col]), *(len(row[col]) for row in rows))
        for col in range(len(headers))
    )
    separator = "-+-".join("-" * width for width in widths)
    header = " | ".join(text.ljust(widths[i]) for i, text in enumerate(headers))
    body = [" | ".join(text.ljust(widths[i]) for i, text in enumerate(row)) for row in rows]
    return "\n".join((header, separator, *body))


def result_to_json(result: ChannelResult) -> dict[str, object]:
    return {
        "index": result.channel_index,
        "name": result.name,
        "frequencies": [
            {"freq_hz": item.freq_hz, "level_dbfs": round(item.level_dbfs, 3)}
            for item in result.levels
        ],
        "verdict": result.verdict,
        "issues": list(result.issues),
    }


def create_json_report(
    media_file: Path,
    media_tracks: Sequence[MediaTrack],
    results: Sequence[ChannelResult],
    structure_issues: Sequence[str],
) -> dict[str, object]:
    tracks = [
        {
            "index": track.audio_index,
            "codec": track.codec,
            "channels": [
                result_to_json(result)
                for result in results
                if result.track_index == track.audio_index
            ],
        }
        for track in media_tracks
    ]
    return {
        "file": str(media_file),
        "ok": not structure_issues and all(result.ok for result in results),
        "structure_issues": list(structure_issues),
        "tracks": tracks,
    }


def write_report(path: Path, report: Mapping[str, object]) -> None:
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"{json.dumps(report, ensure_ascii=False, indent=2)}\n",
            encoding="utf-8",
        )
    except OSError as error:
        raise InputError(f"write JSON report {path}: {error}") from error


def non_negative_float(value: str) -> float:
    number = float(value)
    if not math.isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("must be a non-negative finite number")
    return number


def dbfs_float(value: str) -> float:
    number = float(value)
    if not math.isfinite(number) or number > 0:
        raise argparse.ArgumentTypeError("must be a finite number less than or equal to zero")
    return number


def create_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Analyze audio channel identity via FFT tones")
    parser.add_argument("media_file", type=Path)
    parser.add_argument("expected_json", type=Path)
    parser.add_argument("--json", type=Path, dest="json_output")
    parser.add_argument("--tolerance-db", type=non_negative_float)
    parser.add_argument("--leakage-db", type=dbfs_float, default=-60.0)
    return parser


def run_analysis(args: argparse.Namespace) -> int:
    expected = load_expected(args.expected_json)
    media_tracks = list_audio_tracks(run_ffprobe(args.media_file))
    structure_issues = validate_topology(media_tracks, expected)
    results: tuple[ChannelResult, ...] = ()

    if not structure_issues:
        samples = tuple(decode_track(args.media_file, track) for track in media_tracks)
        results = analyze_samples(
            samples,
            expected,
            args.tolerance_db,
            args.leakage_db,
        )
        print(format_table(results, args.leakage_db))
    else:
        print("Structure failures:")
        for issue in structure_issues:
            print(f"- {issue}")

    report = create_json_report(
        args.media_file,
        media_tracks,
        results,
        structure_issues,
    )
    if args.json_output is not None:
        write_report(args.json_output, report)
    return 0 if report["ok"] else 1


def main() -> int:
    """CLI entry point; returns 0 if all checks pass, 1 on check failure, 2 on error."""
    args = create_parser().parse_args()
    try:
        return run_analysis(args)
    except (InputError, MediaError, KeyError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
