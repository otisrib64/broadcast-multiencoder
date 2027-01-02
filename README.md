> **English** | [Português](README.pt-BR.md)

<img src="docs/images/cover.svg" width="100%" alt="broadcast-multiencoder: many inputs, many audio channels, many outputs. Open-source live encoder for Linux, in Rust and GStreamer, made with AI.">

[![CI](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml/badge.svg)](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--2.0--or--later-blue)](LICENSE)
![Status](https://img.shields.io/badge/status-pre--release-orange)

**Many programs in. Every audio channel on its own. Many destinations out. All of it controlled by API, on a Linux server that needs no screen.**

The engine is written in Rust on top of [GStreamer](https://gstreamer.freedesktop.org/), and each program runs in its own container.

| Built for | Where it stands today |
|---|---|
| **Stability** | Two long tests, of 27 h and 9 h 43 min: 278 failures caused on purpose, 278 recovered. When an input or a destination fails, the program goes on |
| **Reach** | One program feeds many SRT and RTMP destinations, each with its own connection and its own audio mix |
| **Scale** | Need another program? Start another container. 8 programs at 1080p59.94 run together on one RTX 4070 Ti, with [the right preset or codec](docs/measurements.md#how-many-fit-on-one-rtx-4070-ti) |
| **Audio** | Up to 64 discrete channels per program, 8 in the long tests. The goal: 16, proven for days on real SDI |
| **Control** | Destinations, gains, delays, and audio mapping change on air, through an [HTTP and WebSocket API](docs/api.md). Alarms, live events, metrics for Prometheus, and a [guide to build your own dashboard](docs/dashboard.md) |

> [!WARNING]
> **Pre-release.** It has not been on air yet. Run it next to your current encoder, not instead of it. [What is missing](docs/roadmap.md).

[Quick start](#quick-start) · [Run your own program](#run-your-own-program) · [Documentation](docs/README.md) · [Development](#development)

## Coming in the next version

<img src="docs/images/cpu.svg" width="100%" alt="CPU cores used by one program, version 0.3.1 and next version. The same mix on every destination: 4 destinations, 2.0 and 0.5; 8, 3.1 and 0.6; 16, 5.6 and 0.8; 32, 11.1 and 1.3. A different mix on each destination: 4 destinations, 2.1 and 1.1; 8, 3.1 and 1.9; 16, 5.4 and 3.3; 32, 10.8 and 6.2.">

Measured on a Ryzen 7 2700X, with one 1080p59.94 video and eight stereo AAC tracks per destination. The pictures and the coding of the sound are the same as before. [How it was measured](docs/measurements.md#less-cpu-in-the-next-version)

- **Destinations with the same mix share one audio encode.** Each one used to pay for its own.
- **The picture stays on the graphics card** from the decoder to the encoder, also when it is deinterlaced or made smaller.
- **Each AAC encode costs less** in the production image, on processors with AVX2 and FMA.

This is already in the code, and not yet in a published image. To try it, [build the image](#development).

<img src="docs/images/night.svg" width="100%" alt="One night of the next version: five programs for 9 h 43 min on one RTX 4070 Ti. 116 failures caused in the first program, 116 recovered. 5428 one-minute recordings, all good. No input frame lost in the other four programs. 61% of the card's encoder in use.">

The production image ran this test on 2 January 2027. Senders and receivers were software, in the same machine. Next to the five programs, 1603 of 1605 short test runs passed. [What happened in the other two, and everything that was tested](docs/measurements.md#the-night)

## New in 0.3.1 and 0.3.0

- **A sharper picture at 720p**: 2 VMAF points more, now about 1 point behind OBS or less.
- **An API ready for your own dashboard**, with a [guide](docs/dashboard.md) and [working examples](examples/api/README.md). Alarms and events say what is wrong now, and what happened while nobody was looking.
- **What the operator stops stays off air**, even after a crash or a power cut, until somebody starts it.
- **When the input fails**, the last picture stays on air and the sound that still arrives goes on. A slate is optional.
- **H.265 and AV1 over Enhanced RTMP**, and any channel to any position of any destination, on air.

[Full list of changes](CHANGELOG.md) · [Download 0.3.1](https://github.com/otisrib64/broadcast-multiencoder/releases/tag/v0.3.1) · Upgrade `bme-control` first, then the engines.

## Picture quality, next to OBS

| VMAF, this project / OBS | H.264 | H.265 | AV1 |
|---|---|---|---|
| 1080p59.94 at 6 Mbps | 80.2 / 80.1 | 81.2 / 81.4 | 82.2 / 82.3 |
| 720p59.94 at 3 Mbps | 70.5 / 71.1 | 71.4 / 72.1 | 72.7 / 73.4 |

Scored with [VMAF](https://github.com/Netflix/vmaf), the open-source quality metric from Netflix, against [OBS Studio](https://obsproject.com) 33.0.3 on one RTX 4070 Ti. Measured in December 2026 with 0.3.0, and with the scaling filter of 0.3.1 at 720p. [Chart, method, and lower bitrates](docs/measurements.md#picture-quality-next-to-obs)

### See it for yourself

AV1, enlarged with no smoothing. **720p at 3 Mbps:** look at the crest on the shirt. This project is close to OBS.

<a href="docs/picture-comparison.md"><img src="docs/images/comparison/fans-720-face.webp" width="100%" alt="A face and a shirt with a crest, enlarged: original, this project, and OBS, at 720p and 3 Mbps"></a>

**1080p at 6 Mbps:** a tie.

<a href="docs/picture-comparison.md"><img src="docs/images/comparison/fans-1080-face.webp" width="100%" alt="The same face and shirt, enlarged: original, this project, and OBS, at 1080p and 6 Mbps"></a>

[More scenes, full-size pictures, and the score of each scene](docs/picture-comparison.md)

<sub>Pictures: "World Cup", © James Leslie Skinner, [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)</sub>

The project changes all the time, and so will the numbers. Questions about them? [Get in touch](#contributing). Ran your own? [Send your numbers](https://github.com/otisrib64/broadcast-multiencoder/issues/new?template=hardware.yml): they help the project, whatever they show.

## Why it exists

Live production has outgrown one picture and one stereo pair. The same show leaves in several languages, for several platforms, for hours or days. Nobody should have to sit and watch the encoder.

For that job, OBS, vMix, and similar software leave a lot to be desired. They are good at producing the show, but they are desktop programs, made for a person in front of a screen. What is missing is the piece that comes after them: a server that takes the finished program, encodes it, delivers it everywhere, and keeps going when something fails.

Professional hardware encoders, such as the Blackmagic Web Presenter, AJA BRIDGE LIVE, Haivision Makito, and Kiloview, do fill that place. But they are often expensive, out of reach for many productions, limited in protocols and in how many destinations they feed, and sometimes behind the times.

This project tries to take the best of both worlds: the freedom of software and the reliability of a dedicated box. It will never be as stable as an FPGA-based hardware encoder. It can try to get close, at a much lower price. And if the price is low enough, you can afford the best backup there is: **always having two**.

That is what we are building, open to everyone, and it needs the community to get there. If you know GStreamer or Rust, work in live production, or have equipment to test, [come and help](#contributing).

## Where we want to get

The priority is to qualify **four or eight independent SDI programs**, each with 16 audio channels. With eight programs and one video profile per program, the target is eight video encodes feeding 16, 24 or 32 destinations. CPU demand depends on the AAC tracks per destination.

The 27-hour test used four SRT programs with eight channels each. DeckLink capture is experimental. The [16-channel pilot](docs/measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) showed losses at 1080p59.94. [Universal video conversion](docs/video-roadmap.md) guides the long-term architecture.

What comes first is in the [roadmap](docs/roadmap.md).

## Quick start

You need Docker with Compose. No GPU, camera, or streaming account: the demo brings a test camera and a local server.

```bash
git clone https://github.com/otisrib64/broadcast-multiencoder.git
cd broadcast-multiencoder
docker compose -f docker/compose.demo.yml up --build -d
```

The first build takes several minutes. The `server` service (MediaMTX) serves the two RTMP outputs over HTTP on `http://localhost:8888/live/...`. Open both streams and listen to one at a time. The engine encodes the video once for both streams. The [demo configuration](config/examples/demo.yaml) mixes a different pulse into each audio track.

- http://localhost:8888/live/portuguese — slow pulse
- http://localhost:8888/live/english — fast pulse

Stop the simulated camera.

```bash
docker compose -f docker/compose.demo.yml stop camera
```

Wait for the slate and silence. They take over after about a second. Both players stay connected. Restart the camera to bring back live video and sound.

```bash
docker compose -f docker/compose.demo.yml start camera
```

When you finish, run `docker compose -f docker/compose.demo.yml down`.

## How it works

```mermaid
flowchart LR
  CAM[SRT sender] --> IN
  subgraph engine [One container per program]
    IN[Input pipeline<br/>thrown away with each connection] --> PGM[Program<br/>live, freeze or slate, never stops]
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
| The sender dies or freezes | The last picture freezes by default and available audio continues. The demo explicitly selects a slate and silence |
| One destination goes down | Nothing changes on the others. That one reconnects by itself, starting on a keyframe |
| A destination is too slow | It skips to the next keyframe instead of showing a broken picture |
| The sender's clock drifts | The audio is resampled and the picture slips one frame at a time |
| The control service stops | The programs stay on air. They run independently of the control service |

[Architecture](docs/architecture.md) · [Contingency](docs/contingency.md) · [Outputs](docs/outputs-srt-rtmp.md)

## Same video, different audio

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/audio-matrix-dark.svg">
  <img src="docs/images/audio-matrix-light.svg" alt="Eight program channels feeding three destinations, each with its own mix">
</picture>

Destinations using the same profile share encoded video. The audio can be mixed to stereo or kept in separate channels. Channels are discrete: numbered and named, never treated as surround. Gains change on air without a click. [Audio matrix](docs/audio-matrix.md)

## Tested by breaking it

The longest test so far, on 24 and 25 December 2026 with the code of 0.2.0: four programs ran for 27 h on one RTX 4070 Ti. Two of the senders had clocks that were wrong on purpose, and a third sender and its RTMP server were killed or frozen every 10 minutes.

| Measured | Result |
|---|---|
| Frames lost to lateness or full queues | 0. To follow a sender whose clock is 100 ppm off, one frame is skipped or repeated about every 167 s |
| Recovered failures | 162 of 162, and 116 of 116 in the next version. New sender on air in 3.7–4.8 s, RTMP back in 0.5–0.7 s |
| Programs at the same time | 8 at 1080p59.94, about 0.25 CPU core each |
| Latency, input to decoded output | 0.72 s, of which 0.32 s are SRT windows |
| Picture quality against OBS Studio | [A tie at 1080p, about 1 VMAF point behind or less at 720p](docs/measurements.md#picture-quality-next-to-obs) |

CI repeats the failure tests on every change, against the production image itself. [All measurements](docs/measurements.md)

## Is it for you?

| | OBS Studio | This project |
|---|---|---|
| Scenes, overlays, screen capture | **Yes** | No: it comes after your switcher or OBS |
| Runs without a screen, one container per program | Needs a graphics session | **Yes** |
| Audio | 6 mixes, up to 7.1 | **Up to 64 discrete channels, one mix per destination** |
| Input | Almost anything | SRT and [experimental SDI](docs/hardware.md#decklink-qualification) |
| Control | Its own window, WebSocket | HTTP, WebSocket, Prometheus. No screen yet |
| Maturity | **Years on air** | Pre-release |

## Run your own program

1. Get the image: `docker pull ghcr.io/otisrib64/broadcast-multiencoder:0.3.1`, or [build it](#development).
2. The [Compose example](docker/compose.example.yml) runs four programs on one GPU. Copy [the sample program](config/examples/program-4x-8ch-cbr.yaml) to `docker/programs/pgm1/config.yaml` through `docker/programs/pgm4/config.yaml`. In each copy, match `pgm1` and the `PGM1_` variable prefix to the program number. [Configuration reference](docs/configuration.md)
3. Copy [`.env.example`](.env.example) to `.env` and fill in the addresses and keys there. Use a distinct SRT input passphrase for each program.

With this example running, the [control API](docs/api.md) listens on `127.0.0.1:8080`. The four SRT inputs listen on UDP ports 9001 through 9004.

To connect OBS, vMix, YouTube, or a hardware receiver: [what to type on each side](docs/connecting.md).

For a GPU server, read the [hardware guide](docs/hardware.md) first. It explains why 1080i input leaves as 1080p.

## Development

You need stable Rust (CI pins `1.100.1`) and the GStreamer development packages, version 1.24 or later. See the [development guide](docs/development.md) for setup, flags, and how to extend the tests, config, or alarms.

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
| `crates/engine` | [Follow a signal through `bme-engine`](docs/architecture.md#inside-the-engine) |
| `crates/control` | The control API, `bme-control` |
| `crates/core`, `crates/service` | Configuration and shared types; token and logs |
| `tests/` | Media analyzers and end-to-end tests |
| `bench/` | Tools to qualify a server |
| `docs/` | [All documentation](docs/README.md) |

## Contributing

What helps most is a report from hardware we do not have: other NVIDIA cards, real SRT encoders and receivers, bad networks. You do not need to write code for that. [How to contribute](CONTRIBUTING.md) · [Report a vulnerability](SECURITY.md)

Experienced developers are especially welcome: review the code, question the decisions, break it. The project was developed with the help of AI, so a careful human eye is worth a lot here. The [tests](tests) and the [measurements](docs/measurements.md) are open for you to check.

Open an [issue](https://github.com/otisrib64/broadcast-multiencoder/issues) or write to [otisrib64@gmail.com](mailto:otisrib64@gmail.com), in English or Portuguese.

## License

[GPL-2.0-or-later](LICENSE). Use it for anything, including paid work. If you distribute a modified version, share its source under the same license. The production image contains no GPL codec and no proprietary SDK: [third-party notices](THIRD_PARTY_NOTICES.md).
