> **English** | [Português](README.pt-BR.md)

<img src="docs/images/cover.svg" width="100%" alt="broadcast-multiencoder: many inputs, many audio channels, many outputs. Open-source live encoder for Linux, in Rust and GStreamer, made with AI.">

[![CI](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml/badge.svg)](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--2.0--or--later-blue)](LICENSE)
![Status](https://img.shields.io/badge/status-pre--release-orange)

A live encoder for Linux servers, written in Rust on top of [GStreamer](https://gstreamer.freedesktop.org/). It takes many programs in, treats every audio channel on its own, and sends each program to many destinations, all under the control of an API.

| Built for | What that means today |
|---|---|
| **Stability** | 27 h under test with 162 failures caused on purpose, and all 162 recovered. An input or a destination can fail without taking the program down |
| **Reach** | Each program feeds many SRT and RTMP destinations. Each has its own connection and its own audio mix |
| **Scale** | One container per program. 8 programs at 1080p59.94 tested together on one RTX 4070 Ti |
| **Audio** | Up to 64 discrete channels per program in the engine, 8 in the long tests. The goal is 16, proven for days on real SDI |
| **Control** | [HTTP and WebSocket API](docs/api.md): start, stop, and reconnect destinations, change gains, delays, and audio mapping on air. Metrics for Prometheus |

> [!WARNING]
> **Pre-release.** It has not been on air yet. Run it next to your current encoder, not instead of it. [What is missing](docs/roadmap.md).

## Why it exists

OBS, vMix, and similar software leave a lot to be desired when the job is to encode many programs, unattended, for days: many discrete audio channels, many independent destinations, a Linux server with no screen, and deep control from outside. They were made to produce a show, and they do that well. This project wants to be the encoder that comes after them, open to everyone.

## Made with AI, in the open

This project was made with AI, and we do not hide it. AI let someone who works in live production, and knows what is missing there, turn that need into working software. It does not replace experienced engineers. That is why the [tests](tests), the [measurements](docs/measurements.md), and the [limitations](docs/roadmap.md) are all here for you to check.

**If you are an experienced developer, this is where you make the difference.** Review the code, question the decisions, break it, improve it. People who work in live production or have equipment to test help just as much. Open an [issue](https://github.com/otisrib64/broadcast-multiencoder/issues) or write to **[otisrib64@gmail.com](mailto:otisrib64@gmail.com)**, in English or Portuguese.

## Where we want to get

Big goals, on purpose. None of the right column exists yet, and none has a date.

| | Today | The dream |
|---|---|---|
| **Video inputs** | One SRT input per program, 8 programs tested on one server | 8 to 16 inputs per server, mixing SDI, SRT, NDI, OMT, and ST 2110 |
| **Audio** | Up to 64 channels per program in the engine, 8 in the long tests | 16 channels per program, proven for days on real SDI |
| **Processing** | One GPU | Several GPUs, with programs spread among them and moved when one fails |
| **Outputs** | SRT and RTMP | Also NDI, OMT, and ST 2110 |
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
