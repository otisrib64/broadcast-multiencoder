# ADR 0002 — Live engine architecture

- **Status:** accepted (2026-12-23)
- **Supersedes:** the `fallbackswitch → audiomixer` invariant and the "tee per encoder" fan-out of [ADR 0001](0001-media-engine.md) (Addendum 3). GStreamer, Rust, and one container per program stay as decided there.

## Context

The Python PoCs proved feasibility, but their structure does not hold for 24/7 operation:

- One pipeline from input to output ties the output clock and lifetime to the sender: a bad sender could stop or re-time the program.
- `fallbackswitch` returns to the input at the first frame, with no recovery confirmation, so a flapping link flaps on air.
- Leaky queues in front of the muxers drop frames in the middle of a GOP. The stream stays "connected" and shows corrupted pictures.
- A/V delay on raw video costs about 1.8 GB for 10 s of 1080p59.94.
- The control service kept its own copy of the state and reported success without an engine.

## Decision

1. **One clock, disposable input.** Every pipeline of the process shares one system clock and base time. The input (`srtsrc → decode`) is a pipeline created per SRT connection and thrown away with it. The program pipeline (`compositor`/`audiomixer`, `force-live`) never stops and never depends on it.
2. **Frame lock.** Input frames are placed on the program's own frame grid with 0.75-frame hysteresis. Clock drift between sender and engine slips single frames instead of repeating and dropping in bursts at the phase boundary.
3. **Audio clock servo.** Decoded audio is resampled (at most 0.1%, or 0.5% while more than 5 ms off) to stay on its timestamps. `audiomixer` alone tolerates 40 ms of error and then jumps.
4. **Pure contingency state machine** with separate confirmation windows for loss and recovery ([contingency](../contingency.md)).
5. **Delay and fan-out act on encoded units.** One thread retimes units and releases them to every destination. Ten seconds of delay cost megabytes, and timestamps are rewritten in a single place, strictly monotonic.
6. **Each destination owns a pipeline** and a gate. When a destination cannot keep up, the gate discards up to the next keyframe, never part of a GOP. Connect timeout 10 s, stall timeout 5 s (from sink statistics, not from our push count), exponential backoff reset after 20 s of healthy streaming.
7. **The engine is the only source of truth.** `bme-control` polls each engine, forwards commands, and reports `unreachable` instead of guessing. Commands check the program ID of the engine that answers.
8. **Reviewed third-party media dependencies by construction.** (The original Zero-GPL media dependency policy remains a conservative allowlist; first-party code is now GPL-2.0-or-later. See [ADR 0003](0003-project-licensing.md).) The production image takes its media files from an allowlist plus their `ldd` closure. FFmpeg is built from Ubuntu's source with `--disable-gpl`. A gate checks licenses, codecs, and forbidden symbols of what is really in the image.

## Consequences

- (+) Losing, replacing, or changing the input never touches the output sessions.
- (+) Latency is explicit: SRT windows + 150 ms ingest budget + encoder.
- (−) The input is always decoded and re-encoded; there is no pass-through mode.
- (−) When an input format or PMT changes, the live picture returns only at the next keyframe.
- (−) We maintain an FFmpeg build. The periodic CI rebuilds it daily to catch upstream drift.

## Alternatives rejected

| Alternative | Why not |
|---|---|
| Keep `fallbackswitch` and add hysteresis around it | It still shares the clock and segment events with the input; the backward AAC timestamps came from there |
| Remove GPL plugins from Ubuntu's packages | `libgstlibav.so` loads Ubuntu's `libavcodec`, itself built with `--enable-gpl` and linked to x264/x265 |
| Delay lines in raw video | Memory cost, and the delay could not change without touching the encoder |
