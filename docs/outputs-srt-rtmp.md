# Outputs: SRT and RTMP

## SRT

SRT is **transport only**. The payload is MPEG-TS, so audio layout depends on what the downstream receiver expects:

| Format | Layout | Expected compatibility |
|---|---|---|
| **8 stereo AAC PIDs** (proposed default) | PID *k* = channels `(2k−1, 2k)` | Broad (FFmpeg, vMix, MediaMTX). Fixed, documented PID order [E] |
| 2× 8-channel AAC PIDs | Borrowed 7.1 layout | Risky: receivers interpret channels as surround and may downmix [E] |
| SMPTE 302M PCM | Up to 8 channels per PID (`4×4` or `2×8`) | Lossless; limited support in software receivers [O] |
| Multichannel Opus (mapping family 255) | Unassigned discrete channels | Limited support in broadcast receivers [O] |

Each PID carries an ISO 639 language/name descriptor when configured so downstream receivers can identify tracks. Per-destination SRT parameters: mode (`caller`/`listener`), latency, `passphrase`/`pbkeylen` (loaded from secrets), and `streamid`.

### Choosing the SRT window

`latency` must hold at least **4 round trips**, on the input and on each destination. SRT can then ask for a lost packet again more than once.

| Round trip | Window |
|---|---|
| up to 30 ms | 120 ms |
| up to 50 ms | 200 ms |
| up to 100 ms | 400 ms |

Double it above 5% loss. A window that is too short does not disconnect anything: it damages the picture for an instant at each packet that arrives late. [Measurements](audit-2026-12.md#network).

## RTMP

- Classic FLV: **one** stereo AAC audio stream per destination. Multitrack / Enhanced RTMP support is not assumed.
- Stream keys live exclusively in `.env`/secrets—never in YAML files, logs, or API responses.

## Recovery

Each destination runs in its own pipeline: `stopped → connecting → streaming → reconnecting → failed`.

| Rule | Value |
|---|---|
| Not connected in time | 10 s |
| Connected but the peer accepts no bytes | 5 s |
| Backoff | exponential with jitter, reset after 20 s of healthy streaming |
| Destination slower than the stream | above 2 s queued, everything up to the next keyframe is dropped and counted |

A new session starts on a keyframe. Its audio may begin up to 0.4 s after the picture, because audio is held back until that keyframe. A failure on one destination never interrupts the others (`tests/e2e/run.py destination_loss`).

## Transport

With `transport_bitrate_kbps`, SRT carries a constant-muxrate MPEG-TS (null packets fill the rest). Packets leave in one burst per frame, not evenly spaced; the receiver's SRT window absorbs it.
