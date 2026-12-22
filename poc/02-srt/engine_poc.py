#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import re
import signal
import sys
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Final, Literal, cast

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, GObject, Gst

from compensation import (
    DEFAULT_AAC_DELAY_SAMPLES,
    AacCompensation,
    install_aac_compensation,
    non_negative_samples,
)

Format = Literal["p", "i"]
MatrixBackend = Literal["audiomixmatrix", "audioconvert"]
MatrixApi = Literal["Gst.ValueArray", "GObject.Value"]

VIDEO_PID: Final[int] = 0x100
PID_PAD_RE: Final[re.Pattern[str]] = re.compile(r"_([0-9a-fA-F]{4,})$")
AUDIO_16_CAPS: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,"
    "channel-mask=(bitmask)0x0000000000000000"
)
AUDIO_2_CAPS: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,"
    "channel-mask=(bitmask)0x0000000000000003"
)
INITIAL_PTS_LOG_COUNT: Final[int] = 5
PTS_TOLERANCE_NS: Final[int] = 1_000_000


class ConfigError(Exception):
    pass


@dataclass(frozen=True)
class MapEntry:
    pid: int
    source_channel: int
    to: int


@dataclass(frozen=True)
class Config:
    port: int
    format: Format
    map_path: Path
    output: Path
    srt_output: str | None
    pid_timeout_seconds: float
    idle_shutdown_ms: int
    program: str
    compensate_aac_delay_samples: int


@dataclass
class PtsState:
    stage: str
    frames: int = 0
    previous_pts_ns: int | None = None


class JsonLogger:
    def __init__(self, program: str) -> None:
        self.program = program

    def emit(self, level: str, operation: str, **fields: object) -> None:
        event: dict[str, object] = {
            "ts": datetime.now(timezone.utc).isoformat(timespec="milliseconds"),
            "level": level,
            "operation": operation,
            "program": self.program,
            **fields,
        }
        print(json.dumps(event, ensure_ascii=False, separators=(",", ":")), flush=True)


def require_object(value: object, context: str) -> Mapping[str, object]:
    if not isinstance(value, dict):
        raise ConfigError(f"{context}: expected JSON object")
    return cast(Mapping[str, object], value)


def require_list(value: object, context: str) -> Sequence[object]:
    if not isinstance(value, list):
        raise ConfigError(f"{context}: expected JSON list")
    return cast(Sequence[object], value)


def require_int(value: object, context: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ConfigError(f"{context}: expected integer")
    return value


def parse_pid(value: object, context: str) -> int:
    if isinstance(value, int) and not isinstance(value, bool):
        pid = value
    elif isinstance(value, str):
        try:
            pid = int(value, 0)
        except ValueError as error:
            raise ConfigError(f"{context}: invalid PID: {value}") from error
    else:
        raise ConfigError(f"{context}: expected integer or hex string")
    if pid <= 0 or pid > 0x1FFF:
        raise ConfigError(f"{context}: PID out of MPEG-TS range")
    return pid


def parse_entry(value: object, index: int) -> MapEntry:
    context = f"map[{index}]"
    obj = require_object(value, context)
    fields = ("pid", "source_channel", "to")
    missing = [field for field in fields if field not in obj]
    if missing:
        raise ConfigError(f"{context}: missing fields: {', '.join(missing)}")
    entry = MapEntry(
        parse_pid(obj["pid"], f"{context}.pid"),
        require_int(obj["source_channel"], f"{context}.source_channel"),
        require_int(obj["to"], f"{context}.to"),
    )
    if entry.source_channel not in (0, 1):
        raise ConfigError(f"{context}.source_channel: expected 0 or 1")
    if entry.to not in range(1, 17):
        raise ConfigError(f"{context}.to: expected value from 1 to 16")
    return entry


def validate_map(entries: Sequence[MapEntry]) -> None:
    sources = {(entry.pid, entry.source_channel) for entry in entries}
    targets = {entry.to for entry in entries}
    if len(entries) != 16:
        raise ConfigError(f"map: expected 16 entries, found {len(entries)}")
    if len(sources) != len(entries):
        raise ConfigError("map: duplicate PID/source_channel combination")
    if targets != set(range(1, 17)):
        raise ConfigError("map: targets must cover channels 1..16 exactly")
    channels_by_pid: dict[int, set[int]] = {}
    for entry in entries:
        channels_by_pid.setdefault(entry.pid, set()).add(entry.source_channel)
    incomplete = [pid for pid, channels in channels_by_pid.items() if channels != {0, 1}]
    if incomplete:
        text = ", ".join(f"0x{pid:03x}" for pid in sorted(incomplete))
        raise ConfigError(f"map: PIDs missing source channels 0 and 1: {text}")


def load_map(path: Path) -> tuple[MapEntry, ...]:
    try:
        value: object = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise ConfigError(f"read map {path}: {error}") from error
    except json.JSONDecodeError as error:
        raise ConfigError(f"parse map {path}: {error}") from error
    entries = tuple(
        parse_entry(item, index)
        for index, item in enumerate(require_list(value, "map"))
    )
    validate_map(entries)
    return entries


def positive_int(value: str) -> int:
    try:
        number = int(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be an integer") from error
    if number <= 0:
        raise argparse.ArgumentTypeError("must be greater than zero")
    return number


def positive_float(value: str) -> float:
    try:
        number = float(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be a number") from error
    if not math.isfinite(number) or number <= 0:
        raise argparse.ArgumentTypeError("must be a finite number greater than zero")
    return number


def create_parser() -> argparse.ArgumentParser:
    directory = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description="SRT PoC engine with 16 discrete channels")
    parser.add_argument("--port", type=positive_int, default=9000)
    parser.add_argument("--format", choices=("p", "i"), default="p")
    parser.add_argument("--map", type=Path, default=directory / "input_map.json", dest="map_path")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--srt-output")
    parser.add_argument("--pid-timeout-seconds", type=positive_float, default=5.0)
    parser.add_argument("--idle-shutdown-ms", type=positive_int, default=3000)
    parser.add_argument("--program", default="stage4")
    parser.add_argument(
        "--compensate-aac-delay-samples",
        type=non_negative_samples,
        default=DEFAULT_AAC_DELAY_SAMPLES,
        help="AAC priming samples to compensate; 0 disables (default: 1024)",
    )
    return parser


def normalize_srt_output(value: str | None) -> str | None:
    if value is None:
        return None
    if any(ch.isspace() for ch in value):
        raise ConfigError("--srt-output must not contain whitespace")
    uri = value if value.startswith("srt://") else f"srt://{value}"
    separator = "&" if "?" in uri else "?"
    return uri if "mode=" in uri else f"{uri}{separator}mode=caller"


def read_config() -> Config:
    args = create_parser().parse_args()
    video_format: Format = args.format
    output = args.output or Path(f"out/stage4_{video_format}.ts")
    if args.port > 65_535:
        raise ConfigError("--port must be less than or equal to 65535")
    if not args.program:
        raise ConfigError("--program must not be empty")
    return Config(
        port=args.port,
        format=video_format,
        map_path=args.map_path,
        output=output,
        srt_output=normalize_srt_output(args.srt_output),
        pid_timeout_seconds=args.pid_timeout_seconds,
        idle_shutdown_ms=args.idle_shutdown_ms,
        program=args.program,
        compensate_aac_delay_samples=args.compensate_aac_delay_samples,
    )


def create_element(factory: str, name: str) -> Gst.Element:
    element = Gst.ElementFactory.make(factory, name)
    if element is None:
        raise ConfigError(f"create element {name}: factory {factory} unavailable")
    return element


def require_static_pad(element: Gst.Element, name: str) -> Gst.Pad:
    pad = element.get_static_pad(name)
    if pad is None:
        raise ConfigError(f"element {element.name}: missing static pad {name}")
    return pad


def request_pad(element: Gst.Element, name: str) -> Gst.Pad:
    pad = element.request_pad_simple(name)
    if pad is None:
        raise ConfigError(f"element {element.name}: failed to create pad {name}")
    return pad


def link_elements(*elements: Gst.Element) -> None:
    for source, target in zip(elements, elements[1:]):
        if not source.link(target):
            raise ConfigError(f"link {source.name} -> {target.name}")


def link_pad(source: Gst.Pad, target: Gst.Pad, context: str) -> None:
    result = source.link(target)
    if result != Gst.PadLinkReturn.OK:
        raise ConfigError(f"{context}: result {result.value_nick}")


def pair_matrix(pair: int) -> tuple[tuple[float, ...], tuple[float, ...]]:
    left = pair * 2
    right = left + 1
    return tuple(
        tuple(1.0 if channel == selected else 0.0 for channel in range(16))
        for selected in (left, right)
    )


def create_matrix_gvalue(element: Gst.Element, matrix: Sequence[Sequence[float]]) -> GObject.Value:
    prop = element.find_property("matrix")
    if prop is None:
        raise ValueError("missing matrix property")
    matrix_value = GObject.Value()
    matrix_value.init(prop.value_type)
    for row in matrix:
        row_value = GObject.Value()
        row_value.init(prop.value_type)
        for coeff in row:
            coeff_value = GObject.Value()
            coeff_value.init(GObject.TYPE_DOUBLE)
            coeff_value.set_double(coeff)
            Gst.ValueArray.append_value(row_value, coeff_value)
        Gst.ValueArray.append_value(matrix_value, row_value)
    return matrix_value


def create_gst_value_array(matrix: Sequence[Sequence[float]]) -> object:
    rows = [Gst.ValueArray(tuple(row)) for row in matrix]
    return Gst.ValueArray(rows)


def value_array_size(value: object) -> int:
    try:
        return len(cast(Sequence[object], value))
    except TypeError:
        return Gst.ValueArray.get_size(value)


def configure_audiomixmatrix(
    element: Gst.Element,
    matrix: Sequence[Sequence[float]],
) -> MatrixApi:
    element.set_property("in-channels", 16)
    element.set_property("out-channels", 2)
    element.set_property("channel-mask", 3)
    api: MatrixApi = "Gst.ValueArray"
    try:
        element.set_property("matrix", create_gst_value_array(matrix))
    except (AttributeError, TypeError, ValueError):
        api = "GObject.Value"
        element.set_property("matrix", create_matrix_gvalue(element, matrix))
    received = element.get_property("matrix")
    if value_array_size(received) != 2:
        raise ValueError("audiomixmatrix did not retain both matrix rows")
    return api


def select_matrix_backend(logger: JsonLogger) -> MatrixBackend:
    element = create_element("audiomixmatrix", "matrix_probe")
    try:
        api = configure_audiomixmatrix(element, pair_matrix(0))
    except (AttributeError, TypeError, ValueError, GLib.Error) as error:
        logger.emit(
            "WARN",
            "matrix_backend",
            backend="audioconvert",
            reason=f"audiomixmatrix API rejected: {error}",
        )
        return "audioconvert"
    logger.emit("INFO", "matrix_backend", backend="audiomixmatrix", api=api)
    return "audiomixmatrix"


def serialize_matrix(matrix: Sequence[Sequence[float]]) -> str:
    rows = []
    for row in matrix:
        values = ",".join(f"(float){coeff:.1f}" for coeff in row)
        rows.append(f"<{values}>")
    return f"<{','.join(rows)}>"


def video_encoder_description(video_format: Format) -> str:
    keyint = 60 if video_format == "p" else 30
    interlaced = " interlaced=true" if video_format == "i" else ""
    return (
        "x264enc name=video_encoder tune=zerolatency speed-preset=ultrafast "
        f"threads=2 bitrate=8000 key-int-max={keyint} insert-vui=true{interlaced}"
    )


def video_encoder_caps(video_format: Format) -> str:
    common = "video/x-raw,format=I420,width=1920,height=1080,colorimetry=bt709"
    if video_format == "p":
        return f"{common},framerate=60000/1001,interlace-mode=progressive"
    return (
        f"{common},framerate=30000/1001,interlace-mode=interleaved,"
        "field-order=top-field-first"
    )


def frame_period_ns(video_format: Format) -> int:
    rate = 60_000 if video_format == "p" else 30_000
    return Gst.util_uint64_scale(Gst.SECOND, 1_001, rate)


class Engine:
    def __init__(self, config: Config, channel_map: tuple[MapEntry, ...]) -> None:
        self.config = config
        self.channel_map = channel_map
        self.logger = JsonLogger(config.program)
        self.matrix_backend = select_matrix_backend(self.logger)
        self.pipeline = Gst.Pipeline.new("stage4_engine")
        if self.pipeline is None:
            raise ConfigError("create engine pipeline")
        self.loop = GLib.MainLoop()
        self.exit_code = 0
        self.shutdown_requested = False
        self.start_monotonic = time.monotonic()
        self.first_pad_monotonic: float | None = None
        self.last_input_monotonic = self.start_monotonic
        self.discovered_pids: set[int] = set()
        self.audio_buffers = {pid: 0 for pid in self.expected_pids}
        self.input_video_frames = 0
        self.output_video_frames = 0
        self.frame_period_ns = frame_period_ns(config.format)
        self.aac_compensation: AacCompensation | None = None
        self.video_connected = False
        self.dynamic_bins: list[Gst.Element] = []
        self.dynamic_queues: list[Gst.Element] = []
        self.interleave_targets: dict[int, Gst.Pad] = {}
        self.targets_by_pid: dict[int, Gst.Pad] = {}
        self._build_pipeline()

    @property
    def expected_pids(self) -> set[int]:
        return {entry.pid for entry in self.channel_map}

    def _build_pipeline(self) -> None:
        self.config.output.parent.mkdir(parents=True, exist_ok=True)
        self._build_input()
        self._build_common_audio()
        self._build_video()
        self._build_output_mux()
        self._build_audio_pairs()

    def _build_input(self) -> None:
        self.source = create_element("srtsrc", "srt_input")
        self.demux = create_element("tsdemux", "ts_demux")
        self.source.set_property("uri", f"srt://:{self.config.port}?mode=listener")
        self.pipeline.add(self.source)
        self.pipeline.add(self.demux)
        link_elements(self.source, self.demux)
        self.demux.connect("pad-added", self._on_demux_pad_added)

    def _build_common_audio(self) -> None:
        self.interleave = create_element("interleave", "audio_16ch")
        self.interleave.set_property("channel-positions-from-input", False)
        caps = create_element("capsfilter", "audio_16ch_caps")
        caps.set_property("caps", Gst.Caps.from_string(AUDIO_16_CAPS))
        self.audio_tee = create_element("tee", "audio_tee")
        for element in (self.interleave, caps, self.audio_tee):
            self.pipeline.add(element)
        link_elements(self.interleave, caps, self.audio_tee)
        self.interleave_targets = {
            channel: request_pad(self.interleave, f"sink_{channel - 1}")
            for channel in range(1, 17)
        }

    def _build_video(self) -> None:
        description = (
            "queue ! h264parse ! avdec_h264 name=video_decoder ! "
            "identity name=video_raw ! "
            f"{video_encoder_caps(self.config.format)} ! "
            f"{video_encoder_description(self.config.format)} ! "
            "h264parse name=output_video_parse config-interval=-1 ! "
            "video/x-h264,stream-format=byte-stream,alignment=au ! queue"
        )
        self.video_bin = Gst.parse_bin_from_description(description, True)
        self.pipeline.add(self.video_bin)
        decoder = self.video_bin.get_by_name("video_decoder")
        encoder = self.video_bin.get_by_name("video_encoder")
        output_parser = self.video_bin.get_by_name("output_video_parse")
        if decoder is None or encoder is None or output_parser is None:
            raise ConfigError("build video bin: missing internal elements")
        encoder_sink_pad = require_static_pad(encoder, "sink")
        encoder_src_pad = require_static_pad(encoder, "src")
        self._install_pts_diagnostics(encoder_sink_pad, "encoder_input")
        self._install_pts_diagnostics(encoder_src_pad, "encoder_output")
        self._install_caps_logger(require_static_pad(decoder, "src"), "video_input_caps")
        self._install_caps_logger(encoder_sink_pad, "video_encoder_input_caps")
        self._install_caps_logger(require_static_pad(output_parser, "src"), "video_output_caps")

    def _build_output_mux(self) -> None:
        self.mux = create_element("mpegtsmux", "ts_mux")
        self.mux.set_property("alignment", 7)
        tee = create_element("tee", "output_tee")
        file_queue = create_element("queue", "file_queue")
        file_sink = create_element("filesink", "ts_file")
        file_sink.set_property("location", str(self.config.output))
        file_sink.set_property("sync", False)
        for element in (self.mux, tee, file_queue, file_sink):
            self.pipeline.add(element)
        link_elements(self.mux, tee)
        link_elements(tee, file_queue, file_sink)
        self._link_bin_to_mux(self.video_bin, VIDEO_PID)
        if self.config.srt_output is not None:
            self._build_srt_output(tee, self.config.srt_output)

    def _build_srt_output(self, tee: Gst.Element, uri: str) -> None:
        queue = create_element("queue", "srt_output_queue")
        sink = create_element("srtsink", "srt_output")
        sink.set_property("uri", uri)
        sink.set_property("sync", False)
        self.pipeline.add(queue)
        self.pipeline.add(sink)
        link_elements(tee, queue, sink)

    def _build_audio_pairs(self) -> None:
        for pair in range(8):
            pair_bin = self._create_pair_bin(pair)
            self.pipeline.add(pair_bin)
            link_elements(self.audio_tee, pair_bin)
            self._link_bin_to_mux(pair_bin, 0x101 + pair)

    def _create_pair_bin(self, pair: int) -> Gst.Bin:
        # Built in code (not parse_bin): audiomixmatrix in manual mode only negotiates
        # caps after its matrix is set, whereas parse_bin links elements first.
        matrix_name = f"matrix_{pair}"
        if self.matrix_backend == "audiomixmatrix":
            matrix_filter = create_element("audiomixmatrix", matrix_name)
            configure_audiomixmatrix(matrix_filter, pair_matrix(pair))
        else:
            matrix_filter = create_element("audioconvert", matrix_name)
            matrix_filter.set_property("mix-matrix", create_gst_value_array(pair_matrix(pair)))
        caps = create_element("capsfilter", f"pair_caps_{pair}")
        caps.set_property("caps", Gst.Caps.from_string(AUDIO_2_CAPS))
        encoder = create_element("avenc_aac", f"aac_encoder_{pair}")
        encoder.set_property("bitrate", 192000)
        elements = (
            create_element("queue", f"pair_queue_{pair}"),
            matrix_filter,
            caps,
            encoder,
            self._create_aac_compensation(pair),
            create_element("aacparse", f"aacparse_{pair}"),
            create_element("queue", f"pair_output_queue_{pair}"),
        )
        pair_bin = Gst.Bin.new(f"pair_{pair}")
        for element in elements:
            pair_bin.add(element)
        link_elements(*elements)
        pair_bin.add_pad(Gst.GhostPad.new("sink", require_static_pad(elements[0], "sink")))
        pair_bin.add_pad(Gst.GhostPad.new("src", require_static_pad(elements[-1], "src")))
        return pair_bin

    def _link_bin_to_mux(self, source_bin: Gst.Element, pid: int) -> None:
        source = require_static_pad(source_bin, "src")
        target = request_pad(self.mux, f"sink_{pid}")
        link_pad(source, target, f"link {source_bin.name} to PID 0x{pid:03x}")

    def _create_aac_compensation(self, pair: int) -> Gst.Element:
        identity = create_element("identity", f"aac_compensation_{pair}")
        self.aac_compensation = install_aac_compensation(
            identity,
            self.config.compensate_aac_delay_samples,
        )
        if pair == 0:
            self.logger.emit(
                "INFO",
                "aac_delay_compensation",
                samples=self.aac_compensation.samples,
                sample_rate_hz=self.aac_compensation.audio_sample_rate_hz,
                delay_ns=self.aac_compensation.delay_ns,
                enabled=self.aac_compensation.enabled,
                method="identity_handoff_pts_shift",
            )
        return identity

    def _on_demux_pad_added(self, _demux: Gst.Element, pad: Gst.Pad) -> None:
        try:
            self._handle_demux_pad(pad)
        except (ConfigError, GLib.Error, RuntimeError, ValueError) as error:
            self.logger.emit("ERROR", "pad_link", pad=pad.name, error=str(error))
            self.exit_code = 1
            GLib.idle_add(self.request_shutdown, "pad link error")

    def _handle_demux_pad(self, pad: Gst.Pad) -> None:
        pid = extract_pid(pad.name)
        caps = pad.get_current_caps() or pad.query_caps(None)
        self.logger.emit(
            "INFO",
            "pad_discovered",
            pad=pad.name,
            pid=f"0x{pid:03x}" if pid is not None else None,
            caps=caps.to_string(),
        )
        if pid is None:
            self._discard_pad(pad, "PID not recognized in pad name")
            return
        if self.first_pad_monotonic is None:
            self.first_pad_monotonic = time.monotonic()
        if pid in self.targets_by_pid:
            self._relink_pid(pad, pid)
            return
        if pid == VIDEO_PID:
            self._link_video(pad)
            return
        if pid not in self.expected_pids:
            self._discard_pad(pad, f"PID 0x{pid:03x} not in map")
            return
        self._link_audio(pad, pid)

    def _relink_pid(self, pad: Gst.Pad, pid: int) -> None:
        # A new PAT/PMT version makes tsdemux recreate program pads; reuse the
        # existing branch for this PID instead of duplicating it.
        target = self.targets_by_pid[pid]
        previous = target.get_peer()
        if previous is not None:
            previous.unlink(target)
        link_pad(pad, target, f"relink PID 0x{pid:03x}")
        if pid == VIDEO_PID:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_generic_input)
        else:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_audio_pid, pid)
        self.logger.emit("WARN", "pid_relinked", pid=f"0x{pid:03x}", pad=pad.name)

    def _link_video(self, pad: Gst.Pad) -> None:
        target = require_static_pad(self.video_bin, "sink")
        link_pad(pad, target, "link demux video")
        self.targets_by_pid[VIDEO_PID] = target
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_generic_input)
        self.video_connected = True
        self.logger.emit("INFO", "map_applied", pid="0x100", type="video", to="video_encoder")

    def _link_audio(self, pad: Gst.Pad, pid: int) -> None:
        # Elements placed directly in the pipeline (not in a bin): deinterleave pads are
        # later linked to pipeline queues, and pads cannot cross bin boundaries directly.
        name = f"audio_pid_{pid:03x}"
        caps = create_element("capsfilter", f"pid_caps_{pid:03x}")
        caps.set_property("caps", Gst.Caps.from_string(AUDIO_2_CAPS))
        decoder = create_element("avdec_aac", f"decoder_{pid:03x}")
        split = create_element("deinterleave", f"split_{pid:03x}")
        elements = (
            create_element("queue", f"pid_queue_{pid:03x}"),
            create_element("aacparse", f"aacparse_{pid:03x}"),
            decoder,
            create_element("audioconvert", f"pid_conv_{pid:03x}"),
            caps,
            split,
        )
        split.connect("pad-added", self._on_channel_pad_added, pid)
        self._install_caps_logger(require_static_pad(decoder, "src"), "audio_decoded_caps", pid)
        for element in elements:
            self.pipeline.add(element)
        link_elements(*elements)
        target = require_static_pad(elements[0], "sink")
        link_pad(pad, target, f"link PID 0x{pid:03x} to decoder")
        self.targets_by_pid[pid] = target
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_audio_pid, pid)
        for element in elements:
            if not element.sync_state_with_parent():
                raise ConfigError(f"PID 0x{pid:03x}: sync state for {element.name}")
        self.discovered_pids.add(pid)
        self.logger.emit("INFO", "audio_pid_connected", pid=f"0x{pid:03x}", bin=name)

    def _on_channel_pad_added(
        self,
        _split: Gst.Element,
        pad: Gst.Pad,
        pid: int,
    ) -> None:
        try:
            source_channel = extract_pad_index(pad.name)
            entry = self._map_entry(pid, source_channel)
            self._link_interleave_channel(pad, entry)
        except (ConfigError, RuntimeError, ValueError) as error:
            self.logger.emit(
                "ERROR",
                "channel_link",
                pid=f"0x{pid:03x}",
                pad=pad.name,
                error=str(error),
            )
            self.exit_code = 1
            GLib.idle_add(self.request_shutdown, "channel link error")

    def _map_entry(self, pid: int, source_channel: int) -> MapEntry:
        for entry in self.channel_map:
            if entry.pid == pid and entry.source_channel == source_channel:
                return entry
        raise ConfigError(
            f"missing map entry for PID 0x{pid:03x}, source_channel {source_channel}"
        )

    def _link_interleave_channel(self, pad: Gst.Pad, entry: MapEntry) -> None:
        queue = create_element("queue", f"channel_queue_{entry.to}")
        self.pipeline.add(queue)
        self.dynamic_queues.append(queue)
        link_pad(pad, require_static_pad(queue, "sink"), "link deinterleave to queue")
        link_pad(
            require_static_pad(queue, "src"),
            self.interleave_targets[entry.to],
            f"link channel to target {entry.to}",
        )
        if not queue.sync_state_with_parent():
            raise ConfigError(f"channel {entry.to}: sync queue state")
        self.logger.emit(
            "INFO",
            "map_applied",
            pid=f"0x{entry.pid:03x}",
            source_channel=entry.source_channel,
            to=entry.to,
        )

    def _discard_pad(self, pad: Gst.Pad, reason: str) -> None:
        queue = create_element("queue", f"discard_queue_{len(self.dynamic_queues)}")
        sink = create_element("fakesink", f"discard_{len(self.dynamic_queues)}")
        sink.set_property("sync", False)
        self.pipeline.add(queue)
        self.pipeline.add(sink)
        self.dynamic_queues.extend((queue, sink))
        link_elements(queue, sink)
        link_pad(pad, require_static_pad(queue, "sink"), "link discarded pad")
        queue.sync_state_with_parent()
        sink.sync_state_with_parent()
        self.logger.emit("WARN", "pad_ignored", pad=pad.name, reason=reason)

    def _probe_generic_input(
        self,
        _pad: Gst.Pad,
        _info: Gst.PadProbeInfo,
    ) -> Gst.PadProbeReturn:
        self.last_input_monotonic = time.monotonic()
        return Gst.PadProbeReturn.OK

    def _probe_audio_pid(
        self,
        _pad: Gst.Pad,
        _info: Gst.PadProbeInfo,
        pid: int,
    ) -> Gst.PadProbeReturn:
        self.last_input_monotonic = time.monotonic()
        self.audio_buffers[pid] += 1
        return Gst.PadProbeReturn.OK

    def _install_pts_diagnostics(self, pad: Gst.Pad, stage: str) -> None:
        state = PtsState(stage)
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_video_pts, state)

    def _probe_video_pts(
        self,
        _pad: Gst.Pad,
        info: Gst.PadProbeInfo,
        state: PtsState,
    ) -> Gst.PadProbeReturn:
        buffer = info.get_buffer()
        if buffer is None:
            return Gst.PadProbeReturn.OK
        state.frames += 1
        self._count_video_frame(state.stage)
        pts_ns = int(buffer.pts)
        if state.frames <= INITIAL_PTS_LOG_COUNT:
            self._log_initial_pts(state, pts_ns)
        self._check_pts_delta(state, pts_ns)
        return Gst.PadProbeReturn.OK

    def _count_video_frame(self, stage: str) -> None:
        if stage == "encoder_input":
            self.input_video_frames += 1
            return
        self.output_video_frames += 1

    def _log_initial_pts(self, state: PtsState, pts_ns: int) -> None:
        valid_pts = pts_ns != Gst.CLOCK_TIME_NONE
        self.logger.emit(
            "INFO",
            "video_pts",
            stage=state.stage,
            frame=state.frames,
            pts_ns=pts_ns if valid_pts else None,
            pts_ms=round(pts_ns / Gst.MSECOND, 3) if valid_pts else None,
        )

    def _check_pts_delta(self, state: PtsState, pts_ns: int) -> None:
        if pts_ns == Gst.CLOCK_TIME_NONE:
            self._log_irregular_pts(
                state,
                {"reason": "missing_pts", "delta_ns": None},
            )
            return
        previous = state.previous_pts_ns
        state.previous_pts_ns = pts_ns
        if previous is None:
            return
        delta_ns = pts_ns - previous
        if abs(delta_ns - self.frame_period_ns) <= PTS_TOLERANCE_NS:
            return
        self._log_irregular_pts(
            state,
            {
                "reason": "delta_out_of_range",
                "previous_pts_ns": previous,
                "pts_ns": pts_ns,
                "delta_ns": delta_ns,
            },
        )

    def _log_irregular_pts(
        self,
        state: PtsState,
        fields: Mapping[str, object],
    ) -> None:
        self.logger.emit(
            "WARN",
            "pts_irregular",
            stage=state.stage,
            frame=state.frames,
            expected_delta_ns=self.frame_period_ns,
            tolerance_ns=PTS_TOLERANCE_NS,
            **fields,
        )

    def _install_caps_logger(self, pad: Gst.Pad, operation: str, pid: int | None = None) -> None:
        def observe(_pad: Gst.Pad, info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
            event = info.get_event()
            if event is not None and event.type == Gst.EventType.CAPS:
                caps = event.parse_caps()
                fields: dict[str, object] = {"caps": caps.to_string()}
                if pid is not None:
                    fields["pid"] = f"0x{pid:03x}"
                self.logger.emit("INFO", operation, **fields)
            return Gst.PadProbeReturn.OK

        pad.add_probe(Gst.PadProbeType.EVENT_DOWNSTREAM, observe)

    def _check_timers(self) -> bool:
        if self.shutdown_requested:
            return True
        now = time.monotonic()
        idle_ms = (now - self.last_input_monotonic) * 1000
        if idle_ms >= self.config.idle_shutdown_ms:
            self.logger.emit(
                "INFO",
                "input_timeout",
                idle_ms=round(idle_ms),
                limit_ms=self.config.idle_shutdown_ms,
            )
            self.request_shutdown("inactive input")
            return True
        self._check_missing_pids(now)
        return True

    def _check_missing_pids(self, now: float) -> None:
        if self.first_pad_monotonic is None:
            return
        elapsed = now - self.first_pad_monotonic
        missing = self.expected_pids - self.discovered_pids
        if elapsed < self.config.pid_timeout_seconds or not missing:
            return
        for pid in sorted(missing):
            self.logger.emit(
                "ERROR",
                "mapped_pid_missing",
                pid=f"0x{pid:03x}",
                timeout_seconds=self.config.pid_timeout_seconds,
            )
        self.exit_code = 1
        self.request_shutdown("mapped PID missing")

    def request_shutdown(self, reason: str) -> bool:
        if self.shutdown_requested:
            return False
        self.shutdown_requested = True
        self.logger.emit("INFO", "shutdown_requested", reason=reason)
        if not self.pipeline.send_event(Gst.Event.new_eos()):
            self.logger.emit("ERROR", "send_eos", error="pipeline rejected EOS")
            self.exit_code = 1
            self.loop.quit()
            return False
        GLib.timeout_add_seconds(10, self._force_shutdown)
        return False

    def _force_shutdown(self) -> bool:
        if not self.loop.is_running():
            return False
        self.logger.emit("ERROR", "eos_timeout", timeout_seconds=10)
        self.exit_code = 1
        self.loop.quit()
        return False

    def _on_bus_message(self, _bus: Gst.Bus, message: Gst.Message) -> None:
        if message.type == Gst.MessageType.ERROR:
            err, debug = message.parse_error()
            self.logger.emit(
                "ERROR",
                "pipeline_error",
                source=message.src.name if message.src is not None else None,
                error=str(err),
                debug=debug,
            )
            self.exit_code = 1
            self.loop.quit()
        elif message.type == Gst.MessageType.EOS:
            self.logger.emit("INFO", "eos", source="pipeline")
            self.loop.quit()

    def run(self) -> int:
        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._on_bus_message)
        GLib.timeout_add(250, self._check_timers)
        self._install_signals()
        result = self.pipeline.set_state(Gst.State.PLAYING)
        if result == Gst.StateChangeReturn.FAILURE:
            raise RuntimeError("pipeline rejected PLAYING state")
        self.logger.emit(
            "INFO",
            "pipeline_started",
            listener=f"srt://:{self.config.port}",
            output=str(self.config.output),
            matrix_backend=self.matrix_backend,
        )
        try:
            self.loop.run()
        finally:
            self.pipeline.set_state(Gst.State.NULL)
            bus.remove_signal_watch()
            self._log_result()
        return self.exit_code

    def _install_signals(self) -> None:
        def handle_signal(sig_num: int, _frame: object) -> None:
            GLib.idle_add(self.request_shutdown, f"signal {sig_num}")

        signal.signal(signal.SIGINT, handle_signal)
        signal.signal(signal.SIGTERM, handle_signal)

    def _log_result(self) -> None:
        missing = self.expected_pids - self.discovered_pids
        if missing or not self.video_connected:
            self.exit_code = 1
        self.logger.emit(
            "INFO" if self.exit_code == 0 else "ERROR",
            "final_counters",
            input_video_frames=self.input_video_frames,
            output_video_frames=self.output_video_frames,
            audio_buffers_by_pid={
                f"0x{pid:03x}": count
                for pid, count in sorted(self.audio_buffers.items())
            },
            missing_pids=[f"0x{pid:03x}" for pid in sorted(missing)],
            video_present=self.video_connected,
            exit_code=self.exit_code,
        )


def extract_pid(pad_name: str) -> int | None:
    match = PID_PAD_RE.search(pad_name)
    return int(match.group(1), 16) if match is not None else None


def extract_pad_index(pad_name: str) -> int:
    suffix = pad_name.rsplit("_", maxsplit=1)[-1]
    try:
        index = int(suffix)
    except ValueError as error:
        raise ConfigError(f"channel pad without index: {pad_name}") from error
    if index not in (0, 1):
        raise ConfigError(f"unexpected source channel on pad {pad_name}")
    return index


def main() -> int:
    Gst.init(None)
    try:
        config = read_config()
        channel_map = load_map(config.map_path)
        return Engine(config, channel_map).run()
    except (ConfigError, GLib.Error, OSError, RuntimeError, ValueError) as error:
        program = "stage4"
        JsonLogger(program).emit("ERROR", "startup", error=str(error))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
