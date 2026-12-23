#!/usr/bin/env python3
"""Stage 7 PoC: Input keep-alive via GStreamer fallbackswitch.

Proves that when the live primary input drops mid-stream and later recovers:
  - Video switches seamlessly to a matching black/slate fallback stream.
  - Audio switches seamlessly to a matching silence fallback stream.
  - Downstream encoding and MPEG-TS output stay alive continuously with monotonic PTS.
  - Returning primary input reclaims priority without backward PTS jumps.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Final

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

NS_PER_SECOND: Final[int] = 1_000_000_000
NS_PER_MS: Final[int] = 1_000_000
EOS_WAIT_S: Final[int] = 10


@dataclass(frozen=True)
class KeepAliveConfig:
    output_path: Path
    duration_s: float
    drop_start_s: float
    drop_end_s: float
    timeout_ms: int
    width: int
    height: int
    fps: int


def log_event(event: str, **fields: object) -> None:
    payload = {"ts": round(time.time(), 3), "event": event, **fields}
    print(json.dumps(payload, separators=(",", ":")), flush=True)


def make_element(factory: str, name: str, **props: object) -> Gst.Element:
    elem = Gst.ElementFactory.make(factory, name)
    if elem is None:
        raise RuntimeError(f"missing GStreamer element '{factory}'")
    for key, value in props.items():
        prop_name = key.replace("_", "-")
        if isinstance(value, str):
            Gst.util_set_object_arg(elem, prop_name, value)
        else:
            elem.set_property(prop_name, value)
    return elem


def request_fallback_pad(switch: Gst.Element, role: str, priority: int) -> Gst.Pad:
    """Request a sink pad on fallbackswitch and assign priority when supported."""
    pad = switch.request_pad_simple("sink_%u")
    if pad is None:
        pad_name = "sink" if role == "primary" else "fallback_sink"
        pad = switch.get_static_pad(pad_name) or switch.request_pad_simple(pad_name)
    if pad is None:
        raise RuntimeError(f"could not acquire {role} sink pad on {switch.get_name()}")
    if pad.find_property("priority") is not None:
        pad.set_property("priority", priority)
    return pad


def link_elements(*elements: Gst.Element) -> None:
    for upstream, downstream in zip(elements, elements[1:]):
        if not upstream.link(downstream):
            raise RuntimeError(f"failed to link {upstream.get_name()} -> {downstream.get_name()}")


class DropGate:
    """Drops buffers on primary input pads during [drop_start_s, drop_end_s)."""

    def __init__(self, drop_start_s: float, drop_end_s: float) -> None:
        self.drop_start_s = drop_start_s
        self.drop_end_s = drop_end_s
        self.started_at: float | None = None
        self.dropped_counts: dict[str, int] = {"video": 0, "audio": 0}
        self._state: dict[str, str] = {"video": "pass", "audio": "pass"}

    def start(self) -> None:
        self.started_at = time.monotonic()

    def make_probe(self, stream: str):
        def _probe(_pad: Gst.Pad, _info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
            if self.started_at is None:
                return Gst.PadProbeReturn.OK
            elapsed = time.monotonic() - self.started_at
            dropping = self.drop_start_s <= elapsed < self.drop_end_s
            new_state = "drop" if dropping else "pass"
            if new_state != self._state[stream]:
                self._state[stream] = new_state
                log_event("primary_gate", stream=stream, action=new_state, elapsed_s=round(elapsed, 2))
            if dropping:
                self.dropped_counts[stream] += 1
                return Gst.PadProbeReturn.DROP
            return Gst.PadProbeReturn.OK

        return _probe


def build_video_branch(
    pipeline: Gst.Pipeline,
    cfg: KeepAliveConfig,
    gate: DropGate,
    mux: Gst.Element,
) -> tuple[Gst.Element, dict[str, str], Gst.Element]:
    video_caps = Gst.Caps.from_string(
        f"video/x-raw,format=I420,width={cfg.width},height={cfg.height},"
        f"framerate={cfg.fps}/1,colorimetry=bt709"
    )
    prim_src = make_element("videotestsrc", "v_prim_src", is_live=True, pattern="smpte")
    prim_caps = make_element("capsfilter", "v_prim_caps", caps=video_caps)
    prim_q = make_element("queue", "v_prim_q")

    fb_src = make_element("videotestsrc", "v_fb_src", is_live=True, pattern="black")
    fb_caps = make_element("capsfilter", "v_fb_caps", caps=video_caps)
    fb_q = make_element("queue", "v_fb_q")

    vswitch = make_element(
        "fallbackswitch",
        "v_switch",
        timeout=cfg.timeout_ms * NS_PER_MS,
        auto_switch=True,
    )
    vrate = make_element("videorate", "v_rate")
    out_caps = make_element("capsfilter", "v_out_caps", caps=video_caps)
    enc = make_element(
        "x264enc",
        "v_enc",
        tune="zerolatency",
        speed_preset="ultrafast",
        bitrate=2000,
        key_int_max=cfg.fps,
    )
    parse = make_element("h264parse", "v_parse", config_interval=-1)
    enc_q = make_element("queue", "v_enc_q")

    for elem in (prim_src, prim_caps, prim_q, fb_src, fb_caps, fb_q, vswitch, vrate, out_caps, enc, parse, enc_q):
        pipeline.add(elem)

    link_elements(prim_src, prim_caps, prim_q)
    link_elements(fb_src, fb_caps, fb_q)
    link_elements(vswitch, vrate, out_caps, enc, parse, enc_q)

    prim_pad = request_fallback_pad(vswitch, "primary", priority=0)
    fb_pad = request_fallback_pad(vswitch, "fallback", priority=1)
    if prim_q.get_static_pad("src").link(prim_pad) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link primary video to fallbackswitch")
    if fb_q.get_static_pad("src").link(fb_pad) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link fallback video to fallbackswitch")

    prim_caps.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, gate.make_probe("video"))
    if enc_q.get_static_pad("src").link(mux.request_pad_simple("sink_%d")) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link video branch to mpegtsmux")

    return vswitch, {prim_pad.get_name(): "primary", fb_pad.get_name(): "fallback"}, vrate


def build_audio_branch(
    pipeline: Gst.Pipeline,
    cfg: KeepAliveConfig,
    gate: DropGate,
    mux: Gst.Element,
) -> tuple[Gst.Element, dict[str, str], Gst.Element]:
    audio_caps = Gst.Caps.from_string(
        "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2"
    )
    prim_src = make_element("audiotestsrc", "a_prim_src", is_live=True, wave="sine", freq=440.0, volume=0.2)
    prim_caps = make_element("capsfilter", "a_prim_caps", caps=audio_caps)
    prim_q = make_element("queue", "a_prim_q")

    fb_src = make_element("audiotestsrc", "a_fb_src", is_live=True, wave="silence")
    fb_caps = make_element("capsfilter", "a_fb_caps", caps=audio_caps)
    fb_q = make_element("queue", "a_fb_q")

    aswitch = make_element(
        "fallbackswitch",
        "a_switch",
        timeout=cfg.timeout_ms * NS_PER_MS,
        auto_switch=True,
    )
    # tolerance=0 is required: audiorate defaults to 40 ms tolerance, which lets
    # fallbackswitch's ~16 ms recovery overlap (gst-plugins-rs imp.rs:1112) leak as a backward PTS jump.
    arate = make_element("audiorate", "a_rate", tolerance=0)
    out_caps = make_element("capsfilter", "a_out_caps", caps=audio_caps)
    enc = make_element("avenc_aac", "a_enc", bitrate=128000)
    parse = make_element("aacparse", "a_parse")
    enc_q = make_element("queue", "a_enc_q")

    for elem in (prim_src, prim_caps, prim_q, fb_src, fb_caps, fb_q, aswitch, arate, out_caps, enc, parse, enc_q):
        pipeline.add(elem)

    link_elements(prim_src, prim_caps, prim_q)
    link_elements(fb_src, fb_caps, fb_q)
    link_elements(aswitch, arate, out_caps, enc, parse, enc_q)

    prim_pad = request_fallback_pad(aswitch, "primary", priority=0)
    fb_pad = request_fallback_pad(aswitch, "fallback", priority=1)
    if prim_q.get_static_pad("src").link(prim_pad) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link primary audio to fallbackswitch")
    if fb_q.get_static_pad("src").link(fb_pad) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link fallback audio to fallbackswitch")

    prim_caps.get_static_pad("src").add_probe(Gst.PadProbeType.BUFFER, gate.make_probe("audio"))
    if enc_q.get_static_pad("src").link(mux.request_pad_simple("sink_%d")) != Gst.PadLinkReturn.OK:
        raise RuntimeError("failed to link audio branch to mpegtsmux")

    return aswitch, {prim_pad.get_name(): "primary", fb_pad.get_name(): "fallback"}, arate


def attach_active_pad_logger(switch: Gst.Element, stream: str, pad_roles: dict[str, str]) -> None:
    last_role: list[str | None] = [None]

    def _emit_current() -> None:
        pad = switch.get_property("active-pad")
        if pad is None:
            return
        role = pad_roles.get(pad.get_name(), pad.get_name())
        if role != last_role[0]:
            last_role[0] = role
            log_event("fallbackswitch_active", stream=stream, pad=pad.get_name(), role=role)

    switch.connect("notify::active-pad", lambda _elem, _pspec: _emit_current())
    _emit_current()


def run_keepalive(cfg: KeepAliveConfig) -> int:
    Gst.init(None)
    cfg.output_path.parent.mkdir(parents=True, exist_ok=True)

    pipeline = Gst.Pipeline.new("stage7-keepalive")
    mux = make_element("mpegtsmux", "mux")
    sink = make_element("filesink", "sink", location=str(cfg.output_path), sync=False)
    pipeline.add(mux)
    pipeline.add(sink)
    link_elements(mux, sink)

    gate = DropGate(cfg.drop_start_s, cfg.drop_end_s)
    vswitch, v_roles, vrate = build_video_branch(pipeline, cfg, gate, mux)
    aswitch, a_roles, arate = build_audio_branch(pipeline, cfg, gate, mux)
    attach_active_pad_logger(vswitch, "video", v_roles)
    attach_active_pad_logger(aswitch, "audio", a_roles)

    loop = GLib.MainLoop()
    outcome = {"code": 0}
    eos_requested = {"done": False}

    def request_shutdown() -> bool:
        if not eos_requested["done"]:
            eos_requested["done"] = True
            log_event("keepalive_eos_requested")
            pipeline.send_event(Gst.Event.new_eos())
            GLib.timeout_add_seconds(EOS_WAIT_S, force_quit)
        return False

    def force_quit() -> bool:
        log_event("keepalive_eos_timeout")
        loop.quit()
        return False

    def on_message(_bus: Gst.Bus, msg: Gst.Message) -> None:
        if msg.type == Gst.MessageType.EOS:
            log_event("keepalive_eos_received")
            loop.quit()
        elif msg.type == Gst.MessageType.ERROR:
            err, debug = msg.parse_error()
            log_event("keepalive_error", error=str(err), debug=str(debug))
            outcome["code"] = 1
            loop.quit()

    bus = pipeline.get_bus()
    bus.add_signal_watch()
    bus.connect("message", on_message)

    log_event(
        "keepalive_start",
        output=str(cfg.output_path),
        duration_s=cfg.duration_s,
        drop_start_s=cfg.drop_start_s,
        drop_end_s=cfg.drop_end_s,
        timeout_ms=cfg.timeout_ms,
    )
    if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
        log_event("keepalive_error", error="pipeline failed to enter PLAYING")
        return 1

    # Wait briefly for preroll/PLAYING before starting drop timer.
    pipeline.get_state(5 * NS_PER_SECOND)
    gate.start()
    # Emit initial active-pad state once PLAYING in case initial active-pad settled before PLAYING.
    for sw, stream, roles in ((vswitch, "video", v_roles), (aswitch, "audio", a_roles)):
        pad = sw.get_property("active-pad")
        if pad is not None:
            log_event("fallbackswitch_active", stream=stream, pad=pad.get_name(), role=roles.get(pad.get_name(), pad.get_name()))

    GLib.timeout_add(int(cfg.duration_s * 1000), request_shutdown)
    try:
        loop.run()
    finally:
        pipeline.set_state(Gst.State.NULL)

    log_event(
        "keepalive_complete",
        dropped_video=gate.dropped_counts["video"],
        dropped_audio=gate.dropped_counts["audio"],
        videorate_duplicate=vrate.get_property("duplicate"),
        videorate_drop=vrate.get_property("drop"),
        audiorate_add=arate.get_property("add"),
        audiorate_drop=arate.get_property("drop"),
        exit_code=outcome["code"],
    )
    return outcome["code"]


def parse_args() -> KeepAliveConfig:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--duration", type=float, default=12.0)
    parser.add_argument("--drop-start", type=float, default=3.0)
    parser.add_argument("--drop-end", type=float, default=8.0)
    parser.add_argument("--timeout-ms", type=int, default=500)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--fps", type=int, default=30)
    args = parser.parse_args()
    if not (0.5 <= args.drop_start < args.drop_end < args.duration):
        parser.error("require 0.5 <= drop-start < drop-end < duration")
    return KeepAliveConfig(
        output_path=args.output,
        duration_s=args.duration,
        drop_start_s=args.drop_start,
        drop_end_s=args.drop_end,
        timeout_ms=args.timeout_ms,
        width=args.width,
        height=args.height,
        fps=args.fps,
    )


def main() -> int:
    return run_keepalive(parse_args())


if __name__ == "__main__":
    raise SystemExit(main())
