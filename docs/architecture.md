# Architecture

Decisions and rejected alternatives: [ADR 0001](adr/0001-media-engine.md) (media engine) and [ADR 0002](adr/0002-live-engine-architecture.md) (live engine).

## Components

```mermaid
flowchart LR
  COMP[Companion / browser / Prometheus] -->|HTTP, WS| CTRL[bme-control]
  CTRL <-->|status poll 500 ms, commands| E1[bme-engine pgm1]
  CTRL <--> E2[bme-engine pgm2]
  E1 & E2 -->|SRT / RTMP / Enhanced RTMP| DEST[Destinations]
```

- **`bme-engine`**: one process and container per program. Owns the media, the state, and a local HTTP API (`/v1/status`, `/v1/command`, `/healthz`).
- **`bme-control`**: stateless mirror ([API](api.md)). Polls every engine, forwards commands, and publishes REST, WebSocket snapshots, and `/metrics`. If it stops, the programs stay on air. It does not start or stop containers; the host service manager or Docker restart policy does.
- **`bme-core`**: configuration, validation, commands, and status types shared by both.
- **`bme-service`** provides both processes with HTTP access checks, logging, event history and shutdown signals.

## Inside the engine

```mermaid
flowchart LR
  subgraph I[Ingest session: select one source]
    SDI[DeckLink SDI] --> RAW[Raw video and embedded PCM]
    SRC[srtsrc] --> DMX[tsdemux] --> DEC[decoders]
  end
  subgraph P[Continuous program]
    LOCK[frame lock] --> COMP[compositor]
    SLATE[slate] --> COMP --> ENC[video encoder per profile]
    BUS[local audio bus] --> MIX[matrix + AAC per destination]
  end
  subgraph F[Fan-out thread]
    DELAY[delay + retime on encoded units]
  end
  RAW --> LOCK
  RAW --> BUS
  DEC --> LOCK
  DEC --> BUS
  ENC & MIX --> DELAY
  DELAY --> G1[gate] --> D1[destination pipeline A]
  DELAY --> G2[gate] --> D2[destination pipeline B]
```

Start in [`crates/engine/src/`](../crates/engine/src/). Follow one program from [`Engine::start`](../crates/engine/src/engine.rs) through the three stages in the diagram. Input sessions and destinations can restart while the program keeps running.

| Stage | Files relative to `src/` | Responsibility |
|---|---|---|
| Entry | `main.rs`, `lib.rs`, `engine.rs` | CLI and watchdog, module declarations, program startup and supervision |
| API and settings | `api.rs`, `settings.rs` | Engine HTTP routes, environment variables, redaction and supported settings |
| Shared transport | `srt_link.rs` | SRT statistics for senders and receivers |
| Input | `input/ingest.rs`, `input/psi.rs` | Capture DeckLink or decode SRT, read the program map and order audio tracks by PID |
| Input timing | `input/input_clock.rs`, `input/stamp_guard.rs`, `input/servo.rs` | Smooth the sender clock, reject stray timestamps and resample decoded audio |
| Program | `program/pipeline.rs`, `program/encoder.rs` | Compose live video and slate, encode video per profile and audio per track |
| On air | `program/contingency.rs`, `program/absent_tracks.rs`, `program/mixer.rs` | Switch between live, freeze and slate, fill missing audio and mix channels |
| Program timing | `program/clock.rs`, `program/timeline.rs`, `program/av_sync.rs` | Share a clock, lock frames, retime output, gate delivery at keyframes and monitor A/V sync |
| Output | `output/fanout.rs`, `output/output_meter.rs` | Delay and pace encoded units, measure buffer margin and feed destinations |
| Delivery | `output/destination.rs`, `output/enhanced_flv.rs`, `output/hevc_flv.rs` | Manage each connection and its retries, package AV1 and HEVC for Enhanced RTMP |
| State | `state/mapping_store.rs`, `state/stop_store.rs`, `state/run_record.rs`, `state/state_file.rs` | Restore audio routing, stopped destinations and the previous run outcome using atomic state files |

## Programs, encodes and destinations

A source owns one video signal and its embedded channels. A program owns the continuous output timeline, contingency policy and local audio bus. Each engine currently binds one source to one program. The input session can restart while the program continues. Eight programs mean eight independent processing chains, each containing several GStreamer pipelines.

A **configuration profile** names a recipe. For example, 1920×1080 at 60000/1001, H.264 High, 6 Mbps CBR, a 120-picture GOP and preset P5. The **codec profile** (High) constrains bitstream tools. The **preset** (P5) selects an encoder speed/quality tradeoff. An **encode** is a running encoder. A **destination** owns an endpoint, mux, transport, reconnect state and audio selection.

[Engine planning](../crates/engine/src/engine.rs) selects referenced video profile IDs once per program. SRT and RTMP can share the same H.264 access units with different packaging. A different mix or URL alone costs no extra video encode. Adding HEVC or a different raster, rate, bitrate or incompatible GOP requires another recipe. Equivalent recipes under different IDs currently run twice. Reuse one ID where parameters match. Before automatically merging recipes, compare effective encoder settings and dynamic control requirements.

## Capacity model

Assume one used video profile per program. Each SRT destination in the multichannel case takes eight AAC stereo pairs. The stereo case takes one pair per destination. Counts follow [plan_destinations](../crates/engine/src/engine.rs) and [build_track_encoder](../crates/engine/src/program/pipeline.rs). Network examples assume 9 Mbps per unicast TS including audio, before IP, SRT and retransmissions.

| Programs | Local channels | Video encodes | Destinations | AAC encodes, stereo | AAC encodes, 16 channels | TS payload |
|---:|---:|---:|---:|---:|---:|---:|
| 4 | 4 × 16 | 4 | 16 | 16 | 128 | 144 Mbps |
| 8 | 8 × 16 | 8 | 16 | 16 | 128 | 144 Mbps |
| 8 | 8 × 16 | 8 | 24 | 24 | 192 | 216 Mbps |
| 8 | 8 × 16 | 8 | 32 | 32 | 256 | 288 Mbps |

These are configuration counts. In a mixed case with one full SRT feed and three stereo feeds per program, eight programs create 88 AAC encoders. With identical full mixes across four destinations, sharing could reduce 256 AAC instances to 64. That is a theoretical instance count. A prototype must demonstrate independent gain ramps, mapping changes and restart behavior before sharing AAC. Measure CPU first.

The [density tests](measurements.md#density) used SRT and eight audio channels. Eight programs consumed about 3.7 GB total GPU memory and 673 MB RAM per engine. The separate 20-second capacity sweep reached 80% encoder load at eight. SDI removes compressed input decoding but adds capture DMA and raw conversion. Neither the available PCIe bandwidth nor sustained 32-destination operation has been measured on the target host.

## Where isolation can break

| Observed mechanism | Risk to verify | Experiment |
|---|---|---|
| [Destination](../crates/engine/src/output/destination.rs) owns its session and retry thread. Its [gate](../crates/engine/src/program/timeline.rs) closes at 2 s queued video and reopens on a keyframe at or below 500 ms | Audio can accumulate unevenly. The gate also checks 64 MiB aggregate queued payload before admission. An empty track suspends the stall timer only with an open gate | Stop one reader, then starve one AAC pair. Record each queue, RSS, reconnect time and other receivers' decoded continuity |
| [Fan-out](../crates/engine/src/output/fanout.rs) drains a shared channel and visits every consumer serially, checking session locks and track membership | An overloaded dispatch thread can build backlog across outputs. A full 16384-unit channel now signals a fatal program error. The timed heap and transport queues are separate | Vary destination count at fixed encodes. Compare release lateness, queue growth, CPU and latency percentiles |
| [Program](../crates/engine/src/program/pipeline.rs) branches have five-buffer video queues. A keyframe request targets all video encoders | A stalled branch can backpressure the common tee. Reconnects can alter GOPs on other profiles | Stall one encoder, then reconnect one destination repeatedly. Inspect sibling GOPs and output cadence |
| The watchdog checks every video and AAC encoder | A single stalled encoder still fails the whole program | Check progress per profile and per decoded receiver independently |
| One process per program shares GPU, CPU, PCIe, NIC and card resources with peers | Saturation or a shared card profile change can disturb multiple programs | Load one program at a time and measure all others. Repeat with simultaneous reconnects |

### Memory and processing

Raw audio is collected into float vectors, routed into bus buffers, mixed per track and serialized back into bytes. [Enhanced FLV](../crates/engine/src/output/enhanced_flv.rs) also materializes tag bytes. Video buffer copies can share payload memory. Count allocations, retained buffers and actual host/device transfers before estimating copy cost. At 1080p59.94, eight 8-bit 4:2:0 streams represent about 1.49 GB/s per raw pass. Ten retained frames per program represent about 249 MB total before padding and pool overhead.

For future [format conversion](video-roadmap.md#hdr-and-universal-conversion), preserve the source description and branch before irreversible downsampling. The first used encoder currently selects an 8-bit 4:2:0 canvas. A later 4:2:2 branch cannot recover discarded chroma. Compare scaling before and after rate reduction on progressive inputs. Check field handling separately. Keep device selection local to the program so future GPU placement can be evaluated independently of failover.

## Clock, sync, and latency

- Within one engine, pipelines share a clock and base time. Each program starts its own timeline. Compare timestamps across programs only after establishing a common reference.
- On SRT, the arrival of each clock reference is smoothed before anything is timed by it, so an uneven sender moves sound and picture **together**. The demuxer sees only the sender's own clock: it has a filter of its own, and the correction goes on each unit after it. The correction changes by at most 0.25%; a stream that is suddenly too late for the reserve jumps once.
- Video follows the sender's clock by slipping single frames (`FrameLock`), audio by resampling at most 0.5% (`input/servo.rs`).
- Audio and video are retimed by the same rule. A configured delay shifts one against the other and nothing else does.
- A frame may arrive up to **150 ms** (`input.reserve_ms`) after its timestamp before it is dropped. Measured worst case: 66 ms (1080i, three B-frames, no muxer headroom).
- The program composes a frame as soon as all of its input is there, and waits up to the reserve when something is missing. The pace of the output therefore varies, unless the [output buffer](configuration.md#output_buffer) is on: then each unit leaves at a time that depends only on its timestamp.
- The SRT window is not added to that budget: `srtsrc` stamps packets as they leave the window.
- Measured source-to-decoded-output latency: about **0.73 s**, of which 0.32 s are the two SRT windows ([measurements](measurements.md)).

## Failure handling

| Failure | Reaction |
|---|---|
| Input stops delivering pictures | Freeze or explicit slate after `failover_confirm_ms`. SRT releases a silent sender after 2 s |
| SRT client connected without sending anything | Dropped after 5 s, so that the real sender can enter |
| SRT connected without decodable video | Session closed after 8 s |
| Destination refused, dropped, or frozen | Only its pipeline is rebuilt, with backoff |
| Destination slower than the stream | Gate drops and counts units until the queue drains and a keyframe arrives |
| Nobody reads the log | Lines are dropped and counted (`log_lines_dropped`); the program goes on |
| Any required encoder stops producing | Watchdog exits the engine with an error, by force if the encoder does not let go within 2 s. Recovery depends on the container restart policy |
| `SIGTERM` | Request shutdown, wait up to the grace period for workers including fan-out and record incomplete shutdown. Pipeline teardown can take additional time, but the process ends within 7 s, or 9 s while the state is still on its way to a slow disk: container runtimes kill it after 10 s |

## Security

- The engine and control APIs require a bearer token (`BME_API_TOKEN`, at least 16 characters) on any non-loopback address. Only `/healthz` is open. Without a token, on loopback, requests from web pages are refused.
- Keys and passphrases come from the environment and are redacted from logs and errors.
- Containers run as an unprivileged user, read-only, without capabilities, each with only its own program's secrets.

## Qualification boundary and optional synchronization

The initial latency target is **below 1,000 ms from physical SDI arrival to server packet egress**. Include capture DMA, driver queues, frame selection, deinterlacing, conversion, audio alignment, encode reorder and lookahead, intentional delays, optional pacing, mux, local SRT or RTMP queues, kernel and NIC. Timestamp the same identifiable picture at the input and its first and last original payload packets at egress using a calibrated common reference. Use last-packet latency for acceptance. Correlate packet traces with mux logs before encryption. Report clock uncertainty, median, p95, p99, maximum and missed deadlines. Log retransmissions separately. Internet paths, remote buffering, decoding and display are outside this budget. Existing loopback numbers measure another boundary.

Study optional alignment at capture, processed PTS, encoded DTS, mux PCR and actual packet departure. Measure relative skew with a common flash and audio impulse. Estimate fixed delay separately from rate error. Use shared reference or calibrated clock translation before comparing unrelated timestamps. A fixed offset may need bounded holding. Sustained drift may need controlled resampling. Account for the latency cost of the slowest participant and define removal of an unhealthy member before introducing shared barriers. Matching departure times cannot guarantee matching playout across networks.

Keep one independent capture per program today. Future sharing needs ownership outside either program, independent consumer queues and a policy for reconfiguration while another consumer is on air. For future video conversion, carry field order, rational rate, chroma, depth, color metadata and timestamps through shared stages. Benchmark a 10-bit 4:2:2 master against early conversion, including 1080p to UHD, before choosing a default. Native interlaced output means a coded stream. Physical SDI playout is outside this phase.
