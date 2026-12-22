"""Isolated per-destination output pipeline decoupled from encoding.

The main pipeline delivers already-encoded samples (via appsink) and ignores
downstream results: destination errors, slowness, or drops remain contained here.
On failure, the destination pipeline is torn down and recreated with exponential
backoff; upon recovery, video resumes on a keyframe.
"""
from __future__ import annotations

import random
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Final, Literal, Protocol

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

from destination_safety import (  # noqa: E402
    DestinationProtocol,
    build_pipeline_description,
    redact_secrets,
)

State = Literal["connecting", "streaming", "reconnecting", "stopping", "stopped"]
SampleType = Literal["video", "audio"]

INITIAL_BACKOFF_S: Final[float] = 1.0
MAX_BACKOFF_S: Final[float] = 30.0
JITTER: Final[float] = 0.2
# Each appsrc buffers at most 2 s; beyond that it drops oldest buffers (slow destination).
DESTINATION_QUEUE_MAX_NS: Final[int] = 2 * Gst.SECOND
APPSRC_LEAKY_DOWNSTREAM: Final[int] = 2
CONNECTION_WATCH_INTERVAL_MS: Final[int] = 500
# Proof of live connection: RTMP server responded / SRT completed handshake and sent bytes.
CONNECTION_STATS_FIELD: Final[dict[str, str]] = {"rtmp": "in-bytes-total", "srt": "bytes-sent-total"}


class Logger(Protocol):
    def emit(self, level: str, operation: str, **fields: object) -> None: ...


@dataclass(frozen=True)
class Destination:
    name: str
    protocol: DestinationProtocol
    address: str


@dataclass
class Counters:
    sent: dict[str, int] = field(default_factory=lambda: {"video": 0, "audio": 0})
    dropped_disconnected: int = 0
    dropped_until_keyframe: int = 0
    failures: int = 0


def next_backoff_s(attempt: int, random_draw: float) -> float:
    """Delay before `attempt` (1, 2, ...): exponential with cap and +-20% jitter."""
    base = min(MAX_BACKOFF_S, INITIAL_BACKOFF_S * 2 ** (attempt - 1))
    return base * (1 - JITTER + 2 * JITTER * random_draw)


def pipeline_description(destination: Destination) -> str:
    return build_pipeline_description(destination.protocol, destination.address)


class DestinationOutput:
    def __init__(
        self,
        destination: Destination,
        logger: Logger,
        request_keyframe: Callable[[], None],
        on_stopped: Callable[[str], None],
    ) -> None:
        self.destination = destination
        self.logger = logger
        self.request_keyframe = request_keyframe
        self.on_stopped = on_stopped
        self.counters = Counters()
        self.state: State = "connecting"
        self.attempt = 0
        self.pipeline: Gst.Pipeline | None = None
        self.waiting_for_keyframe = True
        # appsink invokes deliver() on the streaming thread; pipeline creation/teardown
        # runs on the GLib main loop.
        self.lock = threading.Lock()

    def start(self) -> None:
        pipeline = Gst.parse_launch(pipeline_description(self.destination))
        if not isinstance(pipeline, Gst.Pipeline):
            raise RuntimeError(f"{self.destination.name}: parse_launch did not create a pipeline")
        for name in ("video", "audio"):
            appsrc = pipeline.get_by_name(name)
            if appsrc is None:
                raise RuntimeError(f"{self.destination.name}: missing appsrc {name}")
            appsrc.set_property("max-time", DESTINATION_QUEUE_MAX_NS)
            appsrc.set_property("max-bytes", 0)
            appsrc.set_property("leaky-type", APPSRC_LEAKY_DOWNSTREAM)
            # Forward each sample's segment: x264enc shifts video by 1000 h, and only
            # the segment brings video and audio to the same running time in the muxer.
            appsrc.set_property("handle-segment-change", True)
        bus = pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._on_message)
        with self.lock:
            self.pipeline = pipeline
            self.waiting_for_keyframe = True
            self._set_state("connecting")
        if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            self._fail("destination pipeline rejected PLAYING")
            return
        self.request_keyframe()
        GLib.timeout_add(CONNECTION_WATCH_INTERVAL_MS, self._watch_connection, pipeline)

    def _watch_connection(self, pipeline: Gst.Pipeline) -> bool:
        """Only transition to 'streaming' once the sink proves the connection is live."""
        if pipeline is not self.pipeline or self.state != "connecting":
            return False
        if self._is_connection_live(pipeline):
            with self.lock:
                self._set_state("streaming")
            return False
        return True

    def _is_connection_live(self, pipeline: Gst.Pipeline) -> bool:
        field_name = CONNECTION_STATS_FIELD.get(self.destination.protocol)
        sink = pipeline.get_by_name("sink")
        if field_name is None or sink is None:
            return self.counters.sent["video"] > 0
        ok, value = sink.get_property("stats").get_uint64(field_name)
        return ok and value > 0

    def deliver(self, sample_type: SampleType, sample: Gst.Sample) -> None:
        with self.lock:
            if self.pipeline is None or self.state not in ("connecting", "streaming"):
                self.counters.dropped_disconnected += 1
                return
            if not self._can_send(sample_type, sample):
                self.counters.dropped_until_keyframe += 1
                return
            appsrc = self.pipeline.get_by_name(sample_type)
            if appsrc is None:
                return
            # Return value intentionally ignored: failures arrive via the destination bus.
            appsrc.emit("push-sample", sample)
            self.counters.sent[sample_type] += 1

    def _can_send(self, sample_type: SampleType, sample: Gst.Sample) -> bool:
        # After (re)connecting, hold everything until the first video keyframe; audio waits too.
        if not self.waiting_for_keyframe:
            return True
        if sample_type == "audio":
            return False
        buffer = sample.get_buffer()
        if buffer is None or buffer.has_flags(Gst.BufferFlags.DELTA_UNIT):
            return False
        self.waiting_for_keyframe = False
        return True

    def finish(self) -> None:
        with self.lock:
            pipeline = self.pipeline
            if pipeline is None or self.state not in ("connecting", "streaming"):
                self._stop_without_pipeline()
                return
            self._set_state("stopping")
        for name in ("video", "audio"):
            appsrc = pipeline.get_by_name(name)
            if appsrc is not None:
                appsrc.emit("end-of-stream")

    def _stop_without_pipeline(self) -> None:
        self._set_state("stopped")
        GLib.idle_add(self._notify_stopped)

    def _notify_stopped(self) -> bool:
        self.on_stopped(self.destination.name)
        return False

    def _on_message(self, _bus: Gst.Bus, message: Gst.Message) -> None:
        if message.type == Gst.MessageType.ERROR:
            err, _debug = message.parse_error()
            self._fail(f"{message.src.get_name()}: {redact_secrets(err.message)}")
        elif message.type == Gst.MessageType.EOS:
            self._teardown_pipeline()
            with self.lock:
                self._set_state("stopped")
            self.on_stopped(self.destination.name)

    def _fail(self, reason: str) -> None:
        self._teardown_pipeline()
        with self.lock:
            if self.state in ("stopping", "stopped"):
                self._stop_without_pipeline()
                return
            self.attempt += 1
            self.counters.failures += 1
            wait = next_backoff_s(self.attempt, random.random())
            self._set_state(
                "reconnecting",
                reason=redact_secrets(reason),
                wait_s=round(wait, 2),
            )
        GLib.timeout_add(int(wait * 1000), self._retry_connect)

    def _retry_connect(self) -> bool:
        if self.state == "reconnecting":
            self.start()
        return False

    def _teardown_pipeline(self) -> None:
        with self.lock:
            pipeline, self.pipeline = self.pipeline, None
        if pipeline is not None:
            pipeline.get_bus().remove_signal_watch()
            pipeline.set_state(Gst.State.NULL)

    def _set_state(self, state: State, **fields: object) -> None:
        self.state = state
        level = "WARN" if state == "reconnecting" else "INFO"
        self.logger.emit(
            level,
            "destination_state",
            destination=self.destination.name,
            state=state,
            attempt=self.attempt,
            **fields,
        )
