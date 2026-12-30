# Outputs: SRT and RTMP

## SRT

SRT is transport only: it carries MPEG-TS, and the receiver has to understand what is inside. Several audio channels travel as **stereo AAC tracks**, one PID each, in a fixed order: track 1 is channels 1–2, track 2 is channels 3–4, and so on. FFmpeg and [MediaMTX](glossary.md#broadcast-and-media-terms) (an open-source SRT/RTMP media server) read this layout. SMPTE 302M, Opus, and 8-channel AAC are not implemented. For other broadcast terms, see the [glossary](glossary.md).

The address, in the environment variable, takes the usual SRT parameters: `srt://host:port?mode=caller&latency=300&streamid=…` (`streamid` is an optional identifier servers use to route or label a stream). The passphrase has its own variable.

With `mode=listener` (or no host: `srt://:9000`) the engine waits for the receiver to call. Until then the destination stays in `connecting`, and nothing is queued.

### Choosing the SRT window

`latency` must hold at least **4 round trips**, on the input and on each destination. SRT can then ask for a lost packet again more than once.

| Round trip | Window |
|---|---|
| up to 30 ms | 120 ms |
| up to 50 ms | 200 ms |
| up to 75 ms | **300 ms, the default** |
| up to 100 ms | 400 ms |

An address without `latency` gets 300 ms, and so does an input without `latency_ms`. On a good local network a smaller window is safe and lowers the total latency by as much.

Double it above 5% loss. A window that is too short does not disconnect anything: it damages the picture for an instant at each packet that arrives late. [Measurements](measurements.md#network).

## RTMP

- `protocol: rtmp` carries H.264 and **one** stereo AAC mix per destination.
- `protocol: ertmp` is Enhanced RTMP: the same, plus AV1 and H.265. The server has to support it.
- The stream key comes from the environment and never appears in logs or API answers.

## Which codec goes where

| | SRT | RTMP |
|---|---|---|
| **H.264** | Yes | Yes |
| **H.265** | Yes, on NVENC | Yes, with `ertmp`, on NVENC |
| **AV1** | No: its place in MPEG-TS is [still a draft](https://aomediacodec.github.io/av1-mpeg2-ts/) | Yes, with `ertmp`, on NVENC (RTX 40 or later) |

Destinations of one program may use different codecs. Each codec is one more encode on the GPU.

AV1 and H.265 over RTMP were tested with MediaMTX as the server, not with YouTube or any other platform yet. The engine does not announce its codecs during the handshake (`fourCcList`). MediaMTX does not require it, though other Enhanced RTMP servers may.

## Recovery

Each destination runs in its own pipeline: `stopped → connecting → streaming ⇄ reconnecting`.

| Rule | Value |
|---|---|
| Not connected in time | 10 s (60 s if starved — e.g. waiting for a delay line or first keyframe); a listener waits forever |
| Connected but the peer accepts no bytes | 5 s. A delay that is filling up does not count |
| Backoff | exponential with ±20% jitter, reset after 20 s of healthy streaming; 200 ms for attempts 1–3, then 1 s for a listener |
| Destination slower than the stream | at or above 2 s queued video or 64 MiB total queued bytes, everything up to the next keyframe is dropped and counted; reopens on a keyframe at ≤ 500 ms and < 64 MiB |

A new session starts on a keyframe. Its audio may begin up to 0.4 s after the picture, because audio is held back until that keyframe. A failure on one destination never interrupts the others (`tests/e2e/run.py destination_loss`).

## Transport

With `transport_bitrate_kbps`, SRT carries a constant-muxrate MPEG-TS (null packets fill the rest). Packets leave in one burst per frame, not evenly spaced; the receiver's SRT window absorbs it.

**Known problem: leave it out unless the receiver requires a constant rate.** When a still picture becomes busy, the clock of the MPEG-TS (PCR) runs up to about 1 s ahead of the frames, and a hardware receiver may drop them or lose sync. Without this option the clock stayed right in the same test. See [Troubleshooting](troubleshooting.md#outputs-and-network).
