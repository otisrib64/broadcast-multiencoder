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

## RTMP

- Classic FLV: **one** stereo AAC audio stream per destination. Multitrack / Enhanced RTMP support is not assumed.
- Stream keys live exclusively in `.env`/secrets—never in YAML files, logs, or API responses.

## Recovery

Per-destination state machine: `stopped → connecting → streaming → reconnecting(n) → failed`. Exponential backoff with jitter (1 s up to 30 s max) and optional retry limit. A failure on one destination never interrupts other destinations (see [architecture](architecture.md)).
