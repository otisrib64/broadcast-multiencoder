# Architecture

Decisions and rejected alternatives: [ADR 0001](adr/0001-media-engine.md) (media engine) and [ADR 0002](adr/0002-live-engine-architecture.md) (live engine).

## Components

```mermaid
flowchart LR
  COMP[Companion / browser / Prometheus] -->|HTTP, WS| CTRL[bme-control]
  CTRL <-->|status poll 500 ms, commands| E1[bme-engine pgm1]
  CTRL <--> E2[bme-engine pgm2]
  E1 & E2 -->|SRT / RTMP| DEST[Destinations]
```

- **`bme-engine`**: one process and container per program. Owns the media, the state, and a local HTTP API (`/v1/status`, `/v1/command`, `/healthz`).
- **`bme-control`**: stateless mirror ([API](api.md)). Polls every engine, forwards commands, and publishes REST, WebSocket snapshots, and `/metrics`. If it stops, the programs stay on air. It does not start or stop containers; Docker's restart policy does.
- **`bme-core`**: configuration, validation, commands, and status types shared by both.

## Inside the engine

```mermaid
flowchart LR
  subgraph I[Ingest: one pipeline per SRT connection]
    SRC[srtsrc] --> DMX[tsdemux] --> DEC[decoders]
  end
  subgraph P[Program: never stops]
    LOCK[frame lock] --> COMP[compositor]
    SLATE[slate] --> COMP --> ENC[video encoder per profile]
    BUS[audiomixer, 8..64 ch] --> MIX[matrix + AAC per destination]
  end
  subgraph F[Fan-out thread]
    DELAY[delay + retime on encoded units]
  end
  DEC --> LOCK
  DEC --> BUS
  ENC & MIX --> DELAY
  DELAY --> G1[gate] --> D1[destination pipeline A]
  DELAY --> G2[gate] --> D2[destination pipeline B]
```

| Part | Source | Responsibility |
|---|---|---|
| Ingest | `ingest.rs`, `psi.rs` | Connection lifetime, PID order from the PMT, decode |
| Input clock | `input_clock.rs` | Smooths the arrival of the sender's clock (pure, unit tested) |
| Sync alarm | `av_sync.rs` | Measures and grades the distance between sound and picture |
| Program | `program.rs`, `encoder.rs`, `mixer.rs` | Compositing, encoders, audio matrix |
| Audio clock servo | `servo.rs` | Resamples decoded audio to stay on its timestamps (pure, unit tested) |
| Timeline | `timeline.rs` | Frame lock, retiming, GOP-aware gate (pure, unit tested) |
| Contingency | `contingency.rs` | What is on air (pure, unit tested) |
| Fan-out | `fanout.rs`, `output_meter.rs` | Delay line, output buffer, and delivery |
| Destination | `destination.rs` | Session, timeouts, backoff |

## Clock, sync, and latency

- All pipelines share one clock and base time, so a timestamp means the same instant everywhere.
- The arrival of each clock reference is smoothed before anything is timed by it, so an uneven sender moves sound and picture **together**. The correction changes by at most 0.25%; a stream that is suddenly too late for the reserve jumps once.
- Video follows the sender's clock by slipping single frames (`FrameLock`), audio by resampling at most 0.5% (`servo.rs`).
- Audio and video are retimed by the same rule. A configured delay shifts one against the other and nothing else does.
- A frame may arrive up to **150 ms** (`input.reserve_ms`) after its timestamp before it is dropped. Measured worst case: 66 ms (1080i, three B-frames, no muxer headroom).
- The program composes a frame as soon as all of its input is there, and waits up to the reserve when something is missing. The pace of the output therefore varies, unless the [output buffer](configuration.md#output_buffer) is on: then each unit leaves at a time that depends only on its timestamp.
- The SRT window is not added to that budget: `srtsrc` stamps packets as they leave the window.
- Measured source-to-decoded-output latency: about **0.73 s**, of which 0.32 s are the two SRT windows ([measurements](measurements.md)).

## Failure handling

| Failure | Reaction |
|---|---|
| Sender lost or silent | Slate after `failover_confirm_ms`; the listener is free again after 2 s of silence |
| Client connected without sending anything | Dropped after 5 s, so that the real sender can enter |
| Connected without decodable video | Session closed after 8 s |
| Destination refused, dropped, or frozen | Only its pipeline is rebuilt, with backoff |
| Destination slower than the stream | Whole GOP tails dropped and counted; the others are unaffected |
| Nobody reads the log | Lines are dropped and counted (`log_lines_dropped`); the program goes on |
| Encoder stops producing | Process exits with an error; the container restarts it |
| `SIGTERM` | Destinations close cleanly and all threads end within 5 s |

## Security

- The engine and control APIs require a bearer token (`BME_API_TOKEN`, at least 16 characters) on any non-loopback address. Only `/healthz` is open. Without a token, on loopback, requests from web pages are refused.
- Keys and passphrases come from the environment and are redacted from logs and errors.
- Containers run as an unprivileged user, read-only, without capabilities, each with only its own program's secrets.
