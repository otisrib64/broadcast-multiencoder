#!/usr/bin/env python3
"""Synthetic 16-channel SRT/MPEG-TS sender with A/V sync markers.

Generates an SMPTE color-bar video stream (1080p59.94, 720p59.94, or 1080i59.94)
and eight stereo AAC audio tracks carrying prime identification tones from channels.py.
Once per second, inserts a white brightness flash and a 3 kHz beep on channel 1 at the
same PTS (Presentation Timestamp) so measure_sync.py can measure end-to-end A/V offset.
Supports optional clock drift (in ppm) and offline output to a file via `file:PATH`.
"""
from __future__ import annotations

import argparse
import math
import signal
import sys
from dataclasses import dataclass
from typing import Final, Literal

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstController", "1.0")
from gi.repository import GLib, Gst, GstController

from aac_priming import (  # noqa: E402
    DEFAULT_AAC_DELAY_SAMPLES,
    AacCompensation,
    install_aac_compensation,
    non_negative_samples,
)
from channels import CHANNEL_FREQUENCIES_HZ, TONE_VOLUME_LINEAR  # noqa: E402

# Output video scan mode: "p" for progressive frames, "i" for interlaced (two fields per frame).
Format = Literal["p", "i"]

# Samples per audio source buffer (480 samples = 10 ms at 48 kHz).
SAMPLES_PER_BUFFER: Final[int] = 480
# Sync marker beep frequency (Hz) summed into channel 1.
BEEP_FREQUENCY_HZ: Final[float] = 3_000.0
# Sync marker beep duration (ns; 40 ms).
BEEP_DURATION_NS: Final[int] = 40_000_000
# Base flash duration (ns; ~1 frame at 59.94p, or 1 field at 59.94i).
FLASH_DURATION_NS: Final[int] = 16_683_333
# Buffering allowance on per-channel and output audio queues (ns; 2 s).
AUDIO_QUEUE_DURATION_NS: Final[int] = 2_000_000_000
# GStreamer caps string for a single unpositioned 48 kHz float32 mono channel.
AUDIO_MONO_CAPS: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=1,"
    "channel-mask=(bitmask)0x0000000000000000"
)
# Removes buffer/byte caps so early queuing does not stall interleave within the 2 s duration window.
AUDIO_QUEUE: Final[str] = (
    "queue max-size-buffers=0 max-size-bytes=0 "
    f"max-size-time={AUDIO_QUEUE_DURATION_NS}"
)


@dataclass(frozen=True)
class Config:
    """Validated sender CLI configuration.

    `destination` is an srt:// caller URI or `file:PATH`; `duration_seconds` is requested
    runtime (s); `compensate_aac_delay_samples` is AAC priming removed (samples);
    `height` is 720 or 1080 (pixels); `clock_ppm` is simulated clock error in parts per million.
    """
    destination: str
    duration_seconds: float
    format: Format
    compensate_aac_delay_samples: int
    height: int = 1080
    clock_ppm: int = 0


@dataclass(frozen=True)
class BufferCounts:
    """Exact source buffer counts producing an integer number of frames (even for interlaced).

    `input_frames` is total 59.94p source frames; `audio_buffers` is 10 ms audio buffers;
    `actual_duration_seconds` is the resulting stream duration (s).
    """
    input_frames: int
    audio_buffers: int
    actual_duration_seconds: float


def positive_float(value: str) -> float:
    """Parse an argparse value as a finite float strictly greater than zero."""
    try:
        number = float(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be a number") from error
    if not math.isfinite(number) or number <= 0:
        raise argparse.ArgumentTypeError("must be a finite number greater than zero")
    return number


def create_parser() -> argparse.ArgumentParser:
    """Build the command-line argument parser for sender.py."""
    parser = argparse.ArgumentParser(description="Synthetic 16-channel SRT sender")
    parser.add_argument(
        "--destination",
        required=True,
        help="HOST:PORT, URI srt://HOST:PORT?mode=caller, or file:PATH (as fast as possible)",
    )
    parser.add_argument("--duration", type=positive_float, default=12.0)
    parser.add_argument("--format", choices=("p", "i"), default="p")
    parser.add_argument(
        "--height", type=int, choices=(720, 1080), default=1080, help="raster; 720 is progressive only"
    )
    parser.add_argument(
        "--clock-ppm", type=int, default=0, help="run this many parts per million fast (or slow, if negative)"
    )
    parser.add_argument(
        "--compensate-aac-delay-samples",
        type=non_negative_samples,
        default=DEFAULT_AAC_DELAY_SAMPLES,
        help="AAC priming samples to compensate; 0 disables (default: 1024)",
    )
    return parser


def normalize_destination(destination: str) -> str:
    """Normalize a destination into `file:PATH` or an `srt://...mode=caller` URI.

    Raises ValueError on whitespace or an explicit non-caller SRT mode.
    """
    if any(ch.isspace() for ch in destination):
        raise ValueError("--destination must not contain whitespace")
    if destination.startswith("file:"):
        return destination
    uri = destination if destination.startswith("srt://") else f"srt://{destination}"
    if "?" not in uri:
        return f"{uri}?mode=caller"
    if "mode=" not in uri:
        return f"{uri}&mode=caller"
    if "mode=caller" not in uri:
        raise ValueError("--destination must use mode=caller")
    return uri


def read_config() -> Config:
    """Parse CLI arguments into a validated Config.

    Raises ValueError for invalid destinations or `--format i` with `--height 720`.
    """
    args = create_parser().parse_args()
    video_format: Format = args.format
    if video_format == "i" and args.height != 1080:
        raise ValueError("--format i requires --height 1080")
    return Config(
        destination=normalize_destination(args.destination),
        duration_seconds=args.duration,
        format=video_format,
        compensate_aac_delay_samples=args.compensate_aac_delay_samples,
        height=args.height,
        clock_ppm=args.clock_ppm,
    )


def calculate_counts(config: Config) -> BufferCounts:
    """Compute source frame and 10 ms audio buffer counts for `config`.

    Rounds up to a whole 59.94 fps frame count, and forces an even frame count for
    interlaced output so every pair of input frames forms one complete interlaced frame.
    """
    frames = math.ceil(config.duration_seconds * 60_000 / 1_001)
    if config.format == "i" and frames % 2 != 0:
        frames += 1
    actual_duration = frames * 1_001 / 60_000
    return BufferCounts(frames, math.ceil(actual_duration * 100), actual_duration)


def output_rate(video_format: Format) -> tuple[int, int]:
    """Return the rational output frame rate `(num, den)` in frames per second."""
    return (60_000, 1_001) if video_format == "p" else (30_000, 1_001)


def calculate_markers(config: Config, actual_duration: float) -> tuple[int, ...]:
    """Return once-per-second sync marker timestamps (ns) aligned to output frame boundaries.

    Excludes markers at or past `actual_duration` so every emitted marker fits in the stream.
    """
    numerator, denominator = output_rate(config.format)
    markers: list[int] = []
    for second in range(1, math.ceil(actual_duration)):
        frame = math.ceil(second * numerator / denominator)
        pts = Gst.util_uint64_scale(frame, denominator * Gst.SECOND, numerator)
        if pts < round(actual_duration * Gst.SECOND):
            markers.append(pts)
    return tuple(markers)


def pair_selection_matrix(pair: int) -> str:
    """Build a GStreamer `audioconvert mix-matrix` selecting one stereo pair from 16 channels.

    `pair` is 0..7 and picks zero-based channels `(2*pair, 2*pair+1)` at unity gain (1.0).
    """
    channels = (pair * 2, pair * 2 + 1)
    rows = []
    for selected_channel in channels:
        values = [
            "(float)1.0" if channel == selected_channel else "(float)0.0"
            for channel in range(16)
        ]
        rows.append(f"<{','.join(values)}>")
    return f"<{','.join(rows)}>"


def video_description(config: Config, counts: BufferCounts) -> str:
    """Build the GStreamer video branch feeding `ts_mux.sink_256` (PID 256).

    Encodes 16:9 BT.709 (the standard HD color space) H.264 at 8 Mbps with a 1-second GOP
    (Group of Pictures, i.e., keyframe interval: 60 frames at 59.94p, 30 at 29.97i).
    Uses `config-interval=-1` so H.264 SPS/PPS headers (Sequence and Picture Parameter
    Sets, the decoder configuration needed to start decoding) repeat on every keyframe.
    """
    raster = f"width={config.height * 16 // 9},height={config.height}"
    caps_p = (
        f"video/x-raw,format=I420,{raster},framerate=60000/1001,"
        "colorimetry=bt709,interlace-mode=progressive"
    )
    parts = [
        f"videotestsrc pattern=smpte is-live=true num-buffers={counts.input_frames}",
        "videobalance name=flash brightness=0.0",
        caps_p,
        "timeoverlay",
    ]
    if config.format == "i":
        parts.extend(
            (
                "interlace field-pattern=1:1 top-field-first=true",
                "video/x-raw,format=I420,width=1920,height=1080,framerate=30000/1001,"
                "colorimetry=bt709,interlace-mode=interleaved,field-order=top-field-first",
            )
        )
    keyint = 60 if config.format == "p" else 30
    interlaced = " interlaced=true" if config.format == "i" else ""
    parts.extend(
        (
            "x264enc tune=zerolatency speed-preset=ultrafast threads=2 "
            f"bitrate=8000 key-int-max={keyint}{interlaced}",
            "h264parse config-interval=-1",
            "video/x-h264,stream-format=byte-stream,alignment=au",
            "queue name=video_output_queue",
            "ts_mux.sink_256",
        )
    )
    return " ! ".join(parts)


def tone_source_description(index: int, counts: BufferCounts) -> str:
    """Build the GStreamer branch for one prime identification tone (0-based `index` 0..15).

    Channel 1 (index 0) feeds `audio_channel_1` so the sync beep can be summed onto it.
    """
    target = "audio_channel_1." if index == 0 else f"queue name=channel_{index + 1}"
    return (
        "audiotestsrc wave=sine is-live=true "
        f"freq={CHANNEL_FREQUENCIES_HZ[index]} volume={TONE_VOLUME_LINEAR:.10f} "
        f"samplesperbuffer={SAMPLES_PER_BUFFER} num-buffers={counts.audio_buffers} "
        f"! {AUDIO_MONO_CAPS} ! {AUDIO_QUEUE} ! {target}"
    )


def beep_description(counts: BufferCounts) -> str:
    """Build the muted 3 kHz sync-beep branch at volume 0.1 (-20 dBFS), summed into channel 1 only.

    Unlike tests/e2e/far_end.py (which adds the beep to every channel), sync measurement here
    targets channel 1 (position 0).
    """
    return (
        "audiotestsrc wave=sine is-live=true "
        f"freq={BEEP_FREQUENCY_HZ} volume=0.1 samplesperbuffer={SAMPLES_PER_BUFFER} "
        f"num-buffers={counts.audio_buffers} "
        f"! volume name=beep_vol volume=0.0 ! {AUDIO_MONO_CAPS} "
        f"! {AUDIO_QUEUE} ! audio_channel_1."
    )


def audio_sources_description(counts: BufferCounts) -> list[str]:
    """Return GStreamer launch fragments for all 16 tones, the channel-1 mixer, and the beep."""
    channel_1_mixer = (
        f"audiomixer name=audio_channel_1 ! {AUDIO_MONO_CAPS} "
        f"! {AUDIO_QUEUE} ! queue name=channel_1"
    )
    tones = [
        tone_source_description(index, counts)
        for index in range(len(CHANNEL_FREQUENCIES_HZ))
    ]
    return [channel_1_mixer, *tones, beep_description(counts)]


def audio_outputs_description() -> list[str]:
    """Return GStreamer branches splitting the 16-channel bus into 8 stereo AAC-LC tracks.

    Each pair is encoded at 192 kbps and muxed into MPEG-TS PIDs 257..264 with an
    `identity` element placed right after `avenc_aac` for priming compensation.
    Uses channel-mask 0x3 (standard stereo L+R) rather than 0x0 (unpositioned mono/16ch caps).
    """
    caps = (
        "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,"
        "channel-mask=(bitmask)0x0000000000000003"
    )
    return [
        f"audio_tee. ! {AUDIO_QUEUE} ! audioconvert "
        f'mix-matrix="{pair_selection_matrix(pair)}" ! {caps} '
        f"! avenc_aac bitrate=192000 ! identity name=aac_compensation_{pair} "
        f"! aacparse ! queue ! ts_mux.sink_{257 + pair}"
        for pair in range(8)
    ]


def create_pipeline(config: Config, counts: BufferCounts) -> Gst.Pipeline:
    """Construct the complete MPEG-TS sender GStreamer pipeline and link channels in order.

    For `file:` destinations, switches sources to `is-live=false` so encoding runs as fast
    as possible without real-time pacing. Raises RuntimeError if parsing or linking fails.
    """
    caps_16 = (
        "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,"
        "channel-mask=(bitmask)0x0000000000000000"
    )
    path = config.destination.removeprefix("file:")
    is_file = path != config.destination
    sink = "filesink name=output" if is_file else "srtsink name=output"
    parts = [
        f"mpegtsmux name=ts_mux alignment=7 ! queue ! {sink} sync=false",
        video_description(config, counts),
        "interleave name=audio_16ch channel-positions-from-input=false "
        f"! {caps_16} ! tee name=audio_tee",
        *audio_sources_description(counts),
        *audio_outputs_description(),
    ]
    description = " ".join(parts)
    if is_file:
        description = description.replace("is-live=true", "is-live=false")
    pipeline = Gst.parse_launch(description)
    if not isinstance(pipeline, Gst.Pipeline):
        raise RuntimeError("GStreamer did not create a pipeline")
    output = pipeline.get_by_name("output")
    if output is None:
        raise RuntimeError("missing output element")
    output.set_property("location" if is_file else "uri", path)
    link_channels_to_interleave(pipeline)
    return pipeline


def link_channels_to_interleave(pipeline: Gst.Pipeline) -> None:
    """Link `channel_1`..`channel_16` to `audio_16ch` sink pads in explicit numeric order."""
    # interleave numbers channels by pad request order, not by sink_N name;
    # parse_launch varies that order, so request pads in a fixed 1..16 order.
    interleave = get_element(pipeline, "audio_16ch")
    for channel in range(1, len(CHANNEL_FREQUENCIES_HZ) + 1):
        source = get_element(pipeline, f"channel_{channel}").get_static_pad("src")
        target = interleave.request_pad_simple("sink_%u")
        if source is None or target is None:
            raise RuntimeError(f"missing pads for channel {channel}")
        if source.link(target) != Gst.PadLinkReturn.OK:
            raise RuntimeError(f"link channel {channel} to interleave")


def get_element(pipeline: Gst.Pipeline, name: str) -> Gst.Element:
    """Return the named element from `pipeline`, or raise RuntimeError if missing."""
    element = pipeline.get_by_name(name)
    if element is None:
        raise RuntimeError(f"missing element {name}")
    return element


def compensate_aac_delay(
    pipeline: Gst.Pipeline,
    samples: int,
) -> AacCompensation:
    """Install AAC priming compensation on all eight stereo AAC encoder branches."""
    compensations = [
        install_aac_compensation(get_element(pipeline, f"aac_compensation_{pair}"), samples)
        for pair in range(8)
    ]
    return compensations[0]


def schedule_step_control(
    element: Gst.Element,
    prop_name: str,
    markers_ns: tuple[int, ...],
    duration_ns: int,
) -> None:
    """Bind step-function automation (0.0 -> 1.0 -> 0.0) on an element property.

    Each marker turns `prop_name` to 1.0 (absolute scale) for `duration_ns` nanoseconds.
    Raises RuntimeError if GStreamer refuses a control point or binding.
    """
    controller = GstController.InterpolationControlSource.new()
    controller.set_property("mode", GstController.InterpolationMode.NONE)
    points = [(0, 0.0)]
    for marker in markers_ns:
        points.extend(((marker, 1.0), (marker + duration_ns, 0.0)))
    for timestamp, value in points:
        if not controller.set(timestamp, value):
            raise RuntimeError(f"schedule {prop_name} at PTS {timestamp}")
    binding = GstController.DirectControlBinding.new_absolute(
        element,
        prop_name,
        controller,
    )
    if binding is None or not element.add_control_binding(binding):
        raise RuntimeError(f"bind absolute control for {prop_name}")


def flash_duration_ns(video_format: Format) -> int:
    """Return the video flash pulse duration (ns): 1 frame (p) or 2 fields (i)."""
    # In 1080i the flash covers both fields of a frame; a single 59.94p frame
    # would become a single field and might be missed in interlaced output.
    return FLASH_DURATION_NS * (2 if video_format == "i" else 1)


def schedule_markers(
    pipeline: Gst.Pipeline,
    markers_ns: tuple[int, ...],
    video_format: Format,
) -> None:
    """Schedule simultaneous white video flashes and 3 kHz audio beeps at `markers_ns`."""
    # is-live sources use running-time and segments starting at zero, so their
    # PTS share the same origin as the stream-time consumed by controllers.
    # In `file:` mode `is-live=false` likewise starts timestamps at zero.
    flash = get_element(pipeline, "flash")
    beep = get_element(pipeline, "beep_vol")
    schedule_step_control(flash, "brightness", markers_ns, flash_duration_ns(video_format))
    schedule_step_control(beep, "volume", markers_ns, BEEP_DURATION_NS)


def log_markers(markers_ns: tuple[int, ...]) -> None:
    """Write scheduled marker timestamps and durations to stderr for inspection."""
    for index, pts in enumerate(markers_ns, start=1):
        print(
            f"marker {index}: pts={pts} ns ({pts / Gst.SECOND:.6f} s), "
            f"flash={FLASH_DURATION_NS} ns, beep={BEEP_DURATION_NS} ns",
            file=sys.stderr,
            flush=True,
        )


def drifting_clock(ppm: int) -> Gst.Clock:
    """A clock like another machine's: it starts together with ours and slowly walks away.

    `set_calibration(internal, external, rate_num, rate_denom)` anchors both clocks at `now`
    and scales speed by `(1_000_000 + ppm) / 1_000_000`.
    """
    clock = Gst.SystemClock(name="drifting")
    now = clock.get_internal_time()
    clock.set_calibration(now, now, 1_000_000 + ppm, 1_000_000)
    return clock


def run_pipeline(pipeline: Gst.Pipeline) -> int:
    """Play `pipeline` until EOS, error, SIGINT, or SIGTERM, returning 0 on EOS or 1 on error.

    Blocks on the GLib main loop and tears the pipeline down to NULL once PLAYING starts.
    Raises RuntimeError before entering teardown if transitioning to PLAYING fails immediately.
    """
    loop = GLib.MainLoop()
    result = {"code": 0}

    def on_message(_bus: Gst.Bus, message: Gst.Message) -> None:
        if message.type == Gst.MessageType.ERROR:
            err, detail = message.parse_error()
            print(
                f"error: pipeline: {err}; debug={detail or 'unavailable'}",
                file=sys.stderr,
            )
            result["code"] = 1
            loop.quit()
        elif message.type == Gst.MessageType.EOS:
            loop.quit()

    def handle_shutdown(_signum: int, _frame: object) -> None:
        GLib.idle_add(pipeline.send_event, Gst.Event.new_eos())

    bus = pipeline.get_bus()
    bus.add_signal_watch()
    bus.connect("message", on_message)
    signal.signal(signal.SIGINT, handle_shutdown)
    signal.signal(signal.SIGTERM, handle_shutdown)
    if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
        raise RuntimeError("pipeline rejected PLAYING state")
    try:
        loop.run()
    finally:
        pipeline.set_state(Gst.State.NULL)
        bus.remove_signal_watch()
    return result["code"]


def main() -> int:
    """CLI entry point; returns 0 on clean finish, 1 on pipeline error, 2 on config error."""
    Gst.init(None)
    try:
        config = read_config()
        counts = calculate_counts(config)
        markers = calculate_markers(config, counts.actual_duration_seconds)
        pipeline = create_pipeline(config, counts)
        compensation = compensate_aac_delay(
            pipeline,
            config.compensate_aac_delay_samples,
        )
        schedule_markers(pipeline, markers, config.format)
        if config.clock_ppm:
            pipeline.use_clock(drifting_clock(config.clock_ppm))
        log_markers(markers)
        print(
            f"sender: format={config.format!r} destination={config.destination} "
            f"duration={counts.actual_duration_seconds:.3f}s markers={len(markers)} "
            f"aac_delay_samples={compensation.samples} "
            f"aac_delay_ns={compensation.delay_ns}",
            flush=True,
        )
        return run_pipeline(pipeline)
    except (GLib.Error, RuntimeError, ValueError) as error:
        print(f"error: configure sender: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
