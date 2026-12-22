#!/usr/bin/env python3
"""Stage 5: one video encode and one audio encode shared across N destinations.

SRT input (MPEG-TS) -> video (PID 0x100) and the common-mix stereo pair ->
one x264enc and one avenc_aac -> tee -> one isolated pipeline per destination.
"""
from __future__ import annotations

import argparse
import signal
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Final

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstVideo", "1.0")
from gi.repository import GLib, Gst, GstVideo  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
from destination import Destination, DestinationOutput, DestinationProtocol, SampleType  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "02-srt"))
from compensation import (  # noqa: E402
    DEFAULT_AAC_DELAY_SAMPLES,
    install_aac_compensation,
    non_negative_samples,
)
from engine_poc import (  # noqa: E402
    VIDEO_PID,
    Format,
    JsonLogger,
    create_element,
    extract_pid,
    link_pad,
    require_static_pad,
    video_encoder_caps,
    video_encoder_description,
)

STEREO_AUDIO_CAPS: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2"
)
# Per-destination appsink: never blocks the tee; drops buffers if destination falls behind.
APPSINK_MAX_BUFFERS: Final[int] = 240
EOS_TIMEOUT_S: Final[int] = 10


@dataclass(frozen=True)
class Config:
    port: int
    format: Format
    audio_pid: int
    destinations: tuple[Destination, ...]
    compensate_aac_delay_samples: int
    idle_shutdown_ms: int


def parse_destination(value: str) -> Destination:
    name, separator, url = value.partition("=")
    if not separator or not name or not url:
        raise argparse.ArgumentTypeError("use NAME=URL (rtmp://, srt://, or file://)")
    protocols: dict[str, DestinationProtocol] = {
        "rtmp://": "rtmp",
        "srt://": "srt",
        "file://": "file",
    }
    for prefix, protocol in protocols.items():
        if url.startswith(prefix):
            address = url.removeprefix("file://") if protocol == "file" else url
            return Destination(name, protocol, address)
    raise argparse.ArgumentTypeError(f"unsupported protocol: {url}")


def read_config() -> Config:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=9000)
    parser.add_argument("--format", choices=("p", "i"), default="p")
    parser.add_argument(
        "--audio-pid",
        type=lambda v: int(v, 0),
        default=0x101,
        help="PID of the common-mix stereo pair (default 0x101 = channels 1-2)",
    )
    parser.add_argument("--destination", type=parse_destination, action="append", required=True)
    parser.add_argument(
        "--compensate-aac-delay-samples",
        type=non_negative_samples,
        default=DEFAULT_AAC_DELAY_SAMPLES,
    )
    parser.add_argument("--idle-shutdown-ms", type=int, default=3000)
    args = parser.parse_args()
    names = [destination.name for destination in args.destination]
    if len(set(names)) != len(names):
        parser.error("duplicate destination names")
    return Config(
        args.port,
        args.format,
        args.audio_pid,
        tuple(args.destination),
        args.compensate_aac_delay_samples,
        args.idle_shutdown_ms,
    )


class Multidestination:
    def __init__(self, config: Config) -> None:
        self.config = config
        self.logger = JsonLogger("multidestination")
        self.loop = GLib.MainLoop()
        self.targets_by_pid: dict[int, Gst.Pad] = {}
        self.outputs: dict[str, DestinationOutput] = {}
        self.video_appsinks: list[Gst.Element] = []
        self.last_input_buffer: float | None = None
        self.exit_code = 0
        self.stopping = False
        self._build()

    def _build(self) -> None:
        # Fixed portion in a single parse_launch: tees live at pipeline level alongside
        # the destination appsinks, so their pads link directly without extra ghost pads.
        video_format = self.config.format
        description = (
            f"srtsrc name=srt_input uri=srt://:{self.config.port}?mode=listener "
            "! tsdemux name=demux "
            "queue name=video_input ! h264parse ! avdec_h264 ! "
            f"{video_encoder_caps(video_format)} ! {video_encoder_description(video_format)} ! "
            "h264parse config-interval=-1 ! tee name=video_tee allow-not-linked=true "
            f"queue name=audio_input ! aacparse ! avdec_aac ! audioconvert ! {STEREO_AUDIO_CAPS} ! "
            "avenc_aac name=aac_encoder bitrate=192000 ! identity name=aac_compensation ! "
            "aacparse ! tee name=audio_tee allow-not-linked=true"
        )
        pipeline = Gst.parse_launch(description)
        if not isinstance(pipeline, Gst.Pipeline):
            raise RuntimeError("parse_launch did not create a pipeline")
        self.pipeline = pipeline
        self.targets_by_pid[VIDEO_PID] = self._pad("video_input", "sink")
        self.targets_by_pid[self.config.audio_pid] = self._pad("audio_input", "sink")
        compensation = install_aac_compensation(
            self._element("aac_compensation"), self.config.compensate_aac_delay_samples
        )
        self.logger.emit(
            "INFO",
            "aac_delay_compensation",
            samples=compensation.samples,
            delay_ns=compensation.delay_ns,
            method="identity_handoff_pts_shift",
        )
        self._element("demux").connect("pad-added", self._on_pad_added)
        for destination in self.config.destinations:
            self._add_destination(
                destination,
                self._element("video_tee"),
                self._element("audio_tee"),
            )

    def _element(self, name: str) -> Gst.Element:
        element = self.pipeline.get_by_name(name)
        if element is None:
            raise RuntimeError(f"missing element {name}")
        return element

    def _pad(self, element_name: str, pad_name: str) -> Gst.Pad:
        return require_static_pad(self._element(element_name), pad_name)

    def _add_destination(
        self,
        destination: Destination,
        video_tee: Gst.Element,
        audio_tee: Gst.Element,
    ) -> None:
        output = DestinationOutput(
            destination,
            self.logger,
            self._request_keyframe,
            self._on_destination_stopped,
        )
        self.outputs[destination.name] = output
        for sample_type, tee in (("video", video_tee), ("audio", audio_tee)):
            appsink = self._create_appsink(destination, sample_type, output)
            link_pad(
                tee.request_pad_simple("src_%u"),
                require_static_pad(appsink, "sink"),
                f"{destination.name}: {sample_type} tee",
            )
        self.logger.emit(
            "INFO",
            "destination_configured",
            destination=destination.name,
            protocol=destination.protocol,
        )

    def _create_appsink(
        self,
        destination: Destination,
        sample_type: SampleType,
        output: DestinationOutput,
    ) -> Gst.Element:
        appsink = create_element("appsink", f"appsink_{sample_type}_{destination.name}")
        for prop, value in (
            ("sync", False),
            ("async", False),
            ("emit-signals", True),
            ("drop", True),
            ("max-buffers", APPSINK_MAX_BUFFERS),
        ):
            appsink.set_property(prop, value)
        appsink.connect("new-sample", self._on_new_sample, output, sample_type)
        self.pipeline.add(appsink)
        if sample_type == "video":
            self.video_appsinks.append(appsink)
        return appsink

    @staticmethod
    def _on_new_sample(
        appsink: Gst.Element,
        output: DestinationOutput,
        sample_type: SampleType,
    ) -> Gst.FlowReturn:
        sample = appsink.emit("pull-sample")
        if sample is not None:
            output.deliver(sample_type, sample)
        return Gst.FlowReturn.OK

    def _request_keyframe(self) -> None:
        event = GstVideo.video_event_new_upstream_force_key_unit(Gst.CLOCK_TIME_NONE, True, 0)
        if self.video_appsinks:
            self.video_appsinks[0].send_event(event)

    def _on_destination_stopped(self, _name: str) -> None:
        if all(output.state == "stopped" for output in self.outputs.values()):
            self._log_counters()
            self.loop.quit()

    def _log_counters(self) -> None:
        for name, output in self.outputs.items():
            c = output.counters
            self.logger.emit(
                "INFO",
                "destination_counters",
                destination=name,
                sent=c.sent,
                failures=c.failures,
                dropped_disconnected=c.dropped_disconnected,
                dropped_until_keyframe=c.dropped_until_keyframe,
            )

    def _on_pad_added(self, _demux: Gst.Element, pad: Gst.Pad) -> None:
        pid = extract_pid(pad.name)
        target = self.targets_by_pid.get(pid) if pid is not None else None
        if target is None:
            self._discard_pad(pad)
            return
        previous = target.get_peer()
        if previous is not None:
            previous.unlink(target)
            self.logger.emit("WARN", "pid_relinked", pid=f"0x{pid:03x}", pad=pad.name)
        link_pad(pad, target, f"PID 0x{pid:03x}")
        if pid == VIDEO_PID:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._mark_input)
        self.logger.emit("INFO", "pid_connected", pid=f"0x{pid:03x}", pad=pad.name)

    def _discard_pad(self, pad: Gst.Pad) -> None:
        sink = Gst.ElementFactory.make("fakesink", None)
        if sink is None:
            raise RuntimeError("fakesink unavailable")
        sink.set_property("async", False)
        self.pipeline.add(sink)
        sink.sync_state_with_parent()
        link_pad(pad, require_static_pad(sink, "sink"), f"discard {pad.name}")

    def _mark_input(self, _pad: Gst.Pad, _info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
        self.last_input_buffer = time.monotonic()
        return Gst.PadProbeReturn.OK

    def _watch_input(self) -> bool:
        if self.last_input_buffer is None or self.stopping:
            return True
        idle_ms = (time.monotonic() - self.last_input_buffer) * 1000
        if idle_ms >= self.config.idle_shutdown_ms:
            self.shutdown("idle input")
        return True

    def shutdown(self, reason: str) -> None:
        if self.stopping:
            return
        self.stopping = True
        self.logger.emit("INFO", "shutdown_requested", reason=reason)
        self.pipeline.send_event(Gst.Event.new_eos())
        GLib.timeout_add_seconds(EOS_TIMEOUT_S, self._on_eos_timeout)

    def _on_eos_timeout(self) -> bool:
        self.logger.emit("ERROR", "eos_timeout", timeout_seconds=EOS_TIMEOUT_S)
        self.exit_code = 1
        self.loop.quit()
        return False

    def _on_message(self, _bus: Gst.Bus, message: Gst.Message) -> None:
        if message.type == Gst.MessageType.EOS:
            self.logger.emit("INFO", "eos", source="pipeline")
            for output in self.outputs.values():
                output.finish()
        elif message.type == Gst.MessageType.ERROR:
            err, debug = message.parse_error()
            self.logger.emit(
                "ERROR",
                "pipeline_error",
                source=message.src.get_name(),
                error=err.message,
                debug=debug,
            )
            self.exit_code = 1
            self.loop.quit()

    def run(self) -> int:
        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._on_message)
        GLib.timeout_add(250, self._watch_input)
        for sig in (signal.SIGINT, signal.SIGTERM):
            GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, sig, lambda: self.shutdown("signal") or True)
        if self.pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            self.logger.emit("ERROR", "startup", error="pipeline rejected PLAYING")
            return 1
        self.logger.emit(
            "INFO",
            "pipeline_started",
            destinations=[d.name for d in self.config.destinations],
            video_encoders=1,
            audio_encoders=1,
        )
        for output in self.outputs.values():
            output.start()
        self.loop.run()
        self.pipeline.set_state(Gst.State.NULL)
        return self.exit_code


def main() -> int:
    Gst.init(None)
    return Multidestination(read_config()).run()


if __name__ == "__main__":
    raise SystemExit(main())
