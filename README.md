> **English** | [Português](README.pt-BR.md)

<div align="center">

# broadcast-multiencoder

**A live encoder that stays on air when the input, the network, or a destination fails.**

[![CI](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml/badge.svg)](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--2.0--or--later-blue)](LICENSE)
![Rust](https://img.shields.io/badge/Rust-stable-b7410e?logo=rust&logoColor=white)
![GStreamer](https://img.shields.io/badge/GStreamer-1.28-c4122f)
![Status](https://img.shields.io/badge/status-pre--release-orange)

**27 h with 162 injected failures** &bull; **every one recovered** &bull; **up to 64 audio channels** &bull; **0.25 CPU core per program**

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/input-loss-dark.svg">
  <img src="docs/images/input-loss-light.svg" alt="The camera is unplugged for four seconds. Three destinations go from live to slate to live and never stop.">
</picture>

When a camera link drops, most encoders drop the stream with it. The platform closes the session, and viewers see an error.

Here the output never depends on the input. A sender connects to a pipeline that can be thrown away, and the program behind it keeps producing frames, live or slate. RTMP and SRT destinations hang from that program, each on its own.

It runs on Linux, in Docker, one container per program, on an NVIDIA GPU or on the CPU. The engine is written in Rust on top of GStreamer.

> [!WARNING]
> **Pre-release.** It passed 27 h of failures on a GPU, but it has not been on air yet. Run it next to your current encoder, not instead of it. [What is missing](docs/roadmap.md).

## Why it exists

OBS and vMix are good at producing a show. Neither meets a demand we see in the market: a stable, Linux-based encoder that runs unattended, with many audio channels, many destinations, and high picture quality. This project wants to be that encoder, open to everyone and built on [GStreamer](https://gstreamer.freedesktop.org/).

**It is made with AI, and it needs the community** to reach that level: people who work in live production, know GStreamer or Rust, or have equipment to test. Criticism is as welcome as code. Open an [issue](https://github.com/otisrib64/broadcast-multiencoder/issues) or write to **[otisrib64@gmail.com](mailto:otisrib64@gmail.com)**, in English or Portuguese.

## Where we want to get

Big goals, on purpose. None of the right column exists yet, and none has a date.

| | Today | The dream |
|---|---|---|
| **Video inputs** | One SRT input per program, 8 programs tested on one server | 8 to 16 inputs per server, mixing SDI, SRT, NDI, OMT, and ST 2110 |
| **Audio** | Up to 64 channels per program in the engine, 8 in the long tests | 16 channels per program, proven for days on real SDI |
| **Processing** | One GPU | Several GPUs, with programs spread among them and moved when one fails |
| **Outputs** | SRT and RTMP | Also NDI, OMT, ST 2110, and Enhanced RTMP |
| **Network** | Whatever the system provides | Several network cards: separate media and control, and two paths for the same stream |
| **Operation** | HTTP API and metrics | One organized dashboard with preview, audio meters, and alarms for every program |
| **Picture** | 1080p, SDR, 4:2:0 | 4K, HDR, 4:2:2, and native 1080i |

Is one of these your specialty? [Come and help](#contributing). What comes first is in the [roadmap](docs/roadmap.md).

## Quick start

You need Docker with Compose. No GPU, camera, or streaming account: the demo brings a test camera and a local server.

```bash
git clone https://github.com/otisrib64/broadcast-multiencoder.git
cd broadcast-multiencoder
docker compose -f docker/compose.demo.yml up --build -d
```

The first build takes several minutes. Then open both streams. They have the same picture, encoded once, and different sound:

- http://localhost:8888/live/portuguese
- http://localhost:8888/live/english

Now unplug the camera, and plug it back:

```bash
docker compose -f docker/compose.demo.yml stop camera
docker compose -f docker/compose.demo.yml start camera
```

The slate appears about a second later and the players never disconnect. To clean up: `docker compose -f docker/compose.demo.yml down`.

## How it works

```mermaid
flowchart LR
  CAM[SRT sender] --> IN
  subgraph engine [One container per program]
    IN[Input pipeline<br/>thrown away with each connection] --> PGM[Program<br/>live or slate, never stops]
    PGM --> ENC[One video encode<br/>one audio mix per destination]
    ENC --> A[RTMP pipeline]
    ENC --> B[RTMP pipeline]
    ENC --> C[SRT pipeline]
  end
  A --> YT[Platform A]
  B --> TW[Platform B]
  C --> RX[SRT receiver]
  CTL[Control API] <--> PGM
```

| When this happens | Viewers get |
|---|---|
| The sender dies or freezes | The slate after a time you choose, then live again once the input is steady |
| One destination goes down | Nothing changes on the others. That one reconnects by itself, starting on a keyframe |
| A destination is too slow | It skips to the next keyframe instead of showing a broken picture |
| The sender's clock drifts | The audio is resampled and the picture slips one frame at a time |
| The control service stops | Nothing. The programs do not depend on it |

[Architecture](docs/architecture.md) · [Contingency](docs/contingency.md) · [Outputs](docs/outputs-srt-rtmp.md)

## Same video, different audio

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/audio-matrix-dark.svg">
  <img src="docs/images/audio-matrix-light.svg" alt="Eight program channels feeding three destinations, each with its own mix">
</picture>

Every destination gets the same video. The audio can be mixed to stereo or kept in separate channels. Channels are discrete: numbered and named, never treated as surround. Gains change on air without a click. [Audio matrix](docs/audio-matrix.md)

## Tested by breaking it

Four programs ran for 27 h on one RTX 4070 Ti. Two of the senders had clocks that were wrong on purpose, and a third sender and its RTMP server were killed or frozen every 10 minutes.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/soak-sync-dark.svg">
  <img src="docs/images/soak-sync-light.svg" alt="A/V sync of four engines over 27 hours: every measurement stays between -17.3 and +8.1 ms">
</picture>

| Measured | Result |
|---|---|
| Frames lost to lateness or full queues | 0. To follow a sender whose clock is 100 ppm off, one frame is skipped or repeated about every 167 s |
| Recovered failures | 162 of 162. New sender on air in 3.7–4.8 s, RTMP back in 0.5–0.7 s |
| Programs at the same time | 8 at 1080p59.94, about 0.25 CPU core each |
| Latency, input to decoded output | 0.72 s, of which 0.32 s are SRT windows |
| Picture quality against OBS-like NVENC settings | A tie |

CI repeats the failure tests on every change, against the production image itself. [All measurements](docs/measurements.md)

## Is it for you?

| | OBS Studio | This project |
|---|---|---|
| Scenes, overlays, screen capture | **Yes** | No: it comes after your switcher or OBS |
| Runs without a screen, one container per program | Needs a graphics session | **Yes** |
| Audio | 6 mixes, up to 7.1 | **Up to 64 discrete channels, one mix per destination** |
| Input | Almost anything | SRT only. SDI is [planned](docs/roadmap.md) |
| Control | Its own window, WebSocket | HTTP, WebSocket, Prometheus. No screen yet |
| Maturity | **Years on air** | Pre-release |

## Run your own program

1. Get the image: `docker pull ghcr.io/otisrib64/broadcast-multiencoder:0.2.0`, or [build it](#development).
2. Write a program file. [`program-4x-8ch-cbr.yaml`](config/examples/program-4x-8ch-cbr.yaml) matches the Compose file below. [Every field](docs/configuration.md)
3. Put addresses and keys in `.env`, from [`.env.example`](.env.example). They never go in the program file.
4. Start from [`docker/compose.example.yml`](docker/compose.example.yml): four programs on one GPU and the [control API](docs/api.md).

To connect OBS, vMix, YouTube, or a hardware receiver: [what to type on each side](docs/connecting.md).

For a GPU server, read the [hardware guide](docs/hardware.md) first. It explains why 1080i input leaves as 1080p.

## Development

You need stable Rust and the GStreamer development packages, version 1.24 or later.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pytest -q tests                      # needs numpy
```

The end-to-end tests use real SRT and RTMP peers and real failures. They run in the test image:

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .
docker run --rm broadcast-multiencoder:qa python3 tests/e2e/run.py --encoder x264
```

| Directory | Contents |
|---|---|
| `crates/engine` | The media engine, `bme-engine` |
| `crates/control` | The control API, `bme-control` |
| `crates/core`, `crates/service` | Configuration and shared types; token and logs |
| `tests/` | Media analyzers and end-to-end tests |
| `bench/` | Tools to qualify a server |
| `docs/` | [All documentation](docs/README.md) |

## Contributing

What helps most is a report from hardware we do not have: other NVIDIA cards, real SRT encoders and receivers, bad networks. You do not need to write code for that. [How to contribute](CONTRIBUTING.md) · [Report a vulnerability](SECURITY.md)

## License

[GPL-2.0-or-later](LICENSE). Use it for anything, including paid work. If you distribute a modified version, share its source under the same license. The production image contains no GPL codec and no proprietary SDK: [third-party notices](THIRD_PARTY_NOTICES.md).
