# Outputs: SRT and RTMP

## SRT

SRT is transport only: it carries MPEG-TS, and the receiver has to understand what is inside. Several audio channels travel as **stereo AAC tracks**, one PID each, in a fixed order: track 1 is channels 1–2, track 2 is channels 3–4, and so on. FFmpeg and MediaMTX read this layout. SMPTE 302M, Opus, and 8-channel AAC are not implemented.

The address, in the environment variable, takes the usual SRT parameters: `srt://host:port?mode=caller&latency=200&streamid=…`. The passphrase has its own variable.

With `mode=listener` (or no host: `srt://:9000`) the engine waits for the receiver to call. Until then the destination stays in `connecting`, and nothing is queued.

### Choosing the SRT window

`latency` must hold at least **4 round trips**, on the input and on each destination. SRT can then ask for a lost packet again more than once.

| Round trip | Window |
|---|---|
| up to 30 ms | 120 ms |
| up to 50 ms | 200 ms |
| up to 100 ms | 400 ms |

Double it above 5% loss. A window that is too short does not disconnect anything: it damages the picture for an instant at each packet that arrives late. [Measurements](measurements.md#network).

## RTMP

- Classic RTMP: H.264 and **one** stereo AAC mix per destination. Enhanced RTMP is not implemented.
- The stream key comes from the environment and never appears in logs or API answers.

## Recovery

Each destination runs in its own pipeline: `stopped → connecting → streaming ⇄ reconnecting`.

| Rule | Value |
|---|---|
| Not connected in time | 10 s; a listener waits forever |
| Connected but the peer accepts no bytes | 5 s. A delay that is filling up does not count |
| Backoff | exponential with jitter, reset after 20 s of healthy streaming; at most 1 s for a listener |
| Destination slower than the stream | above 2 s queued, everything up to the next keyframe is dropped and counted |

A new session starts on a keyframe. Its audio may begin up to 0.4 s after the picture, because audio is held back until that keyframe. A failure on one destination never interrupts the others (`tests/e2e/run.py destination_loss`).

## Transport

With `transport_bitrate_kbps`, SRT carries a constant-muxrate MPEG-TS (null packets fill the rest). Packets leave in one burst per frame, not evenly spaced; the receiver's SRT window absorbs it.
