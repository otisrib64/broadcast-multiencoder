# Architecture

> Proposed design, governed by [ADR 0001](adr/0001-media-engine.md). Items marked *[E]* have not yet been proven.

## Components

```mermaid
flowchart TB
  subgraph host[Linux Host + NVIDIA GPU]
    CTRL[control service<br/>REST API + WebSocket + Web UI]
    subgraph p1[container: program 1]
      E1[GStreamer engine]
    end
    subgraph p2[container: program 2]
      E2[GStreamer engine]
    end
    MTX[(Optional MediaMTX)]
  end
  COMP[Bitfocus Companion] -->|HTTP| CTRL
  BROWSER[Browsers] -->|HTTP/WS| CTRL
  CTRL -->|Docker API: start/stop/restart| p1 & p2
  CTRL <-->|Local engine API: state, commands| E1 & E2
  E1 & E2 -->|SRT/RTMP| DEST[External destinations]
  E1 -.->|optional| MTX
```

- **Engine (one per program):** a single process, GStreamer pipeline, configuration, state directory, and log directory. Exposes a minimal local API for status, counters, destination control, and contingency control. Holds no UI state.
- **Control service:** single source of truth for configuration (versioned YAML files per program + secrets in `.env`/secrets). Starts and stops containers, aggregates live state, and broadcasts updates over WebSocket to all connected browsers. Closing a browser has zero effect on streaming.
- **MediaMTX:** optional sidecar running in a separate container or host. The engine streams directly to external destinations.

## Per-program pipeline

```mermaid
flowchart LR
  SRC[input] --> DMX[demux/decode]
  DMX --> VS[video fallbackswitch]
  SLATE['Be Right Back' slate] --> VS
  DMX --> AS[audio fallbackswitch<br/>16 discrete ch]
  SIL[16ch silence] --> AS
  VS --> CONV[explicit conversions<br/>scale/deinterlace/color if configured]
  CONV --> VENC1[profile A encoder] --> TA((tee A))
  CONV --> VENC2[profile B encoder] --> TB((tee B))
  AS --> AT((16ch audio tee))
  AT --> M1[dest 1 matrix] --> AE1[AAC] --> MUX1[flvmux] --> Q1[bounded queue] --> RTMP1
  TA --> MUX1
  AT --> M2[dest 2 matrix] --> AE2[AAC] --> MUX2[flvmux] --> Q2[bounded queue] --> RTMP2
  TA --> MUX2
  AT --> M3[8 pairs] --> AE3[8×AAC] --> MUX3[mpegtsmux] --> Q3[bounded queue] --> SRT
  TB --> MUX3
```

## Destinations and congestion [E]

- Each destination runs in an isolated bin/pipeline with a bounded `queue` (`max-size-time`, e.g., 2 s) and `leaky=downstream`: if a destination stalls, the oldest packets are dropped and counted while other branches never block.
- On a sink error (EOS or connection failure), only that destination's branch/pipeline is torn down and recreated with **exponential backoff** (1, 2, 4… up to 30 s, with jitter). States: `stopped → connecting → streaming → reconnecting(n) → failed`.
- Upon reconnecting, the destination waits for the next keyframe before emitting video.

## Clocking and synchronization [E]

- One clock per pipeline. For SDI, the DeckLink hardware clock is used; for SRT, the system clock with mapped input timestamps (`do-timestamp` / TS PTS).
- Audio and video arrive at the muxer with PTS values referenced to the same clock. The audio matrix does not alter timestamps.
- Contingency (`fallbackswitch`) preserves output cadence by generating slate frames at the exact same frame rate.

## Configuration (versioned schema)

See [`config/examples/program-example.yaml`](../config/examples/program-example.yaml). `config_version` is incremented on every breaking schema change, paired with a documented migration path in `CHANGELOG.md`.

## Future (outside initial scope)

- On-demand preview of one program at a time in the control panel: an extra branch tapped pre-encoder with a low-resolution encoder enabled on demand without restarting the main pipeline.
