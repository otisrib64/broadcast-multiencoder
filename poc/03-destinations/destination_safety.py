"""URI validation, fail-closed secret redaction, and safe destination pipeline assembly.

Pure module (no PyGObject/GStreamer dependency) so unit tests run locally
and in CI before building the container.
"""
from __future__ import annotations

import re
from typing import Final, Literal

DestinationProtocol = Literal["rtmp", "srt", "file"]

DEFAULT_SRT_QUEUE_NS: Final[int] = 3_000_000_000

# Only known SRT URI query keys may appear in error messages.
# Prevents leaking secrets if an operator enters a passphrase without '=' in the query.
KNOWN_SRT_QUERY_KEYS: Final[frozenset[str]] = frozenset({
    "conntimeo",
    "drifttracer",
    "enforced_encryption",
    "fc",
    "iptos",
    "ipttl",
    "kmpreannounce",
    "kmrefreshrate",
    "latency",
    "linger",
    "localaddress",
    "localport",
    "lossmaxttl",
    "maxbw",
    "messageapi",
    "minversion",
    "mode",
    "mss",
    "nakreport",
    "oheadbw",
    "packetfilter",
    "passphrase",
    "payloadsize",
    "pbkeylen",
    "peeridletimeo",
    "peerlatency",
    "poll-timeout",
    "rcvbuf",
    "rcvlatency",
    "rcvsyn",
    "retransmitalgo",
    "sndbuf",
    "snddropdelay",
    "sndsyn",
    "streamid",
    "tlpktdrop",
    "transtype",
    "tsbpdmode",
})

_RE_SRT_SECRET = re.compile(r"(?i)\b(passphrase|streamid)=([^&\s\"']+)")
_RE_USERINFO = re.compile(r"(://)([^/@\s\"']+)@")
_RE_RTMP_KEY = re.compile(r"(?i)(rtmps?://[^/\s\"']+/[^/\s\"']+/)([^\s\"']+)")


def validate_srt_uri(uri: str) -> str:
    """Validate an SRT URI against valueless query params (gst-plugins-bad segfault) and '#'."""
    if not uri.startswith("srt://"):
        raise ValueError("SRT URI must start with srt://")
    if any(ch in uri for ch in ('"', "'", "\n", "\r", " ")):
        raise ValueError("SRT URI contains invalid characters for pipeline description")
    if "#" in uri:
        raise ValueError("SRT URI must not contain fragment '#'")

    _, separator, query = uri.partition("?")
    if not separator:
        return uri

    for param in query.split("&"):
        if not param:
            continue
        if "=" not in param:
            name = param.lower()
            identifier = name if name in KNOWN_SRT_QUERY_KEYS else "unknown key (redacted)"
            raise ValueError(f"invalid SRT URI: parameter '{identifier}' missing '='")
    return uri


def validate_rtmp_address(address: str) -> str:
    """Validate a basic RTMP/RTMPS URL against pipeline description injection."""
    if not (address.startswith("rtmp://") or address.startswith("rtmps://")):
        raise ValueError("RTMP URI must start with rtmp:// or rtmps://")
    if any(ch in address for ch in ('"', "'", "\n", "\r", " ")):
        raise ValueError("RTMP URI contains invalid characters for pipeline description")
    return address


def redact_secrets(text: str) -> str:
    """Strip RTMP stream keys, SRT passphrases/streamids, and URL credentials."""
    cleaned = _RE_USERINFO.sub(r"\1[REDACTED]@", text)
    cleaned = _RE_SRT_SECRET.sub(r"\1=[REDACTED]", cleaned)
    cleaned = _RE_RTMP_KEY.sub(r"\1[REDACTED]", cleaned)
    return cleaned


def build_pipeline_description(
    protocol: DestinationProtocol,
    address: str,
    srt_queue_ns: int = DEFAULT_SRT_QUEUE_NS,
) -> str:
    """Build a safe destination pipeline description (no srtsink CPU spin)."""
    sources = (
        "appsrc name=video format=time is-live=true ! h264parse ! mux.{video_pad} "
        "appsrc name=audio format=time is-live=true ! aacparse ! mux.{audio_pad} "
    )
    if protocol == "rtmp":
        rtmp_url = validate_rtmp_address(address)
        output = f'flvmux name=mux streamable=true ! rtmp2sink name=sink sync=false location="{rtmp_url}"'
        return sources.format(video_pad="video", audio_pad="audio") + output

    if protocol == "srt":
        srt_uri = validate_srt_uri(address)
        queue = (
            "queue name=srt_queue max-size-buffers=0 max-size-bytes=0 "
            f"max-size-time={srt_queue_ns} leaky=downstream"
        )
        # wait-for-connection=true prevents 100% CPU spin on an offline caller (GStreamer >= 1.24).
        sink = f'srtsink name=sink sync=false wait-for-connection=true uri="{srt_uri}"'
        output = f"mpegtsmux name=mux alignment=7 ! {queue} ! {sink}"
        return sources.format(video_pad="sink_256", audio_pad="sink_257") + output

    if any(ch in address for ch in ('"', "'", "\n", "\r")):
        raise ValueError("file path contains invalid characters")
    output = f'mpegtsmux name=mux alignment=7 ! filesink name=sink sync=false location="{address}"'
    return sources.format(video_pad="sink_256", audio_pad="sink_257") + output
