# broadcast-multiencoder

Free software (`GPL-2.0-or-later`) multichannel broadcast encoder for Linux built on **Rust + GStreamer ≥ 1.28**: runs **one isolated Docker container per program**, ingests SRT (and planned Blackmagic DeckLink SDI), processes video + discrete audio channels (`channel-mask=0`), supports independent configurable A/V delays and strict CBR (distinct elementary video bitrate vs. MPEG-TS transport muxrate), and delivers to isolated **SRT** and **RTMP** destinations with input keep-alive and centralized API/Prometheus control.

## Current status (`v0.2.0-dev`)

Works end to end on CPU (in CI) and on an RTX 4070 Ti. **Not yet tested with DeckLink hardware, nor for a full 24 h**: do not put it on air before that ([roadmap](docs/plan.md#roadmap)).

| Area | Status | Evidence |
|---|---|---|
| Live engine: SRT in, SRT/RTMP out, slate, delays, 8-channel matrix | ✅ CPU and NVENC | `tests/e2e/run.py`: real senders, servers, and failures |
| Control API, WebSocket, Prometheus, bearer token | ✅ CPU | `crates/control/tests`, E2E |
| Production image without GPL codecs | ✅ | Allowlist, LGPL FFmpeg build, and a gate that CI proves can fail |
| Four and eight engines on one GPU | ✅ RTX 4070 Ti | [Measurements](docs/audit-2026-12.md#measurements) |
| 1080i output | ⛔ impossible on RTX 40 and earlier: 1080i input is deinterlaced to 1080p59.94 | [Why](docs/research/ada-vs-blackwell-decklink.md) |
| 8 h soak with failures and drifting clocks | ✅ RTX 4070 Ti, no frame lost | `tests/e2e/soak.py` |
| DeckLink SDI input | ⬜ not implemented | |

## Operational baseline (initial targets, not architectural ceilings)

- **4 simultaneous independent encoders** (1 container per program; topology scales to 8+ containers).
- **8 discrete audio channels per program** (48 kHz unpositioned bus; schema/bus scales to 16–64 channels).
- **1080i and 1080p** without mandatory conversions (explicit `interlaced: preserve | deinterlace`; see [Ada vs. Blackwell research](docs/research/ada-vs-blackwell-decklink.md) for Ada's lack of native field NVENC).
- **Independent configurable video and audio delays** (`0..=10000 ms`, bounded queues).
- **CBR** explicitly separating elementary video bitrate (`video_profiles[].bitrate_kbps`) and MPEG-TS transport bitrate (`destinations[].transport_bitrate_kbps`).
- **OBS-comparable CBR visual quality**, measured via `bench/e4_picture_quality.sh` (VMAF and XPSNR).
- **SRT and RTMP outputs** with automatic exponential-backoff reconnection and failure isolation.
- **Reference lab environment:** Ubuntu Server 26.04 LTS in a Proxmox VM with RTX 4070 Ti 12 GB (Ada Lovelace) GPU passthrough and Blackmagic DeckLink Duo 2 (expansion: Blackwell + DeckLink Quad 2).

HDR, 4K UHD, and ST 2110 are deprioritized for this milestone while their contracts remain intact in `crates/core`.

## Architecture

```mermaid
flowchart LR
  IN[SRT input<br/>one pipeline per connection] --> PGM[Program: live or slate<br/>never stops]
  PGM --> ENC[Shared video encode<br/>+ audio mix per destination]
  ENC --> FAN[Delay + fan-out]
  FAN --> D1[Isolated RTMP pipeline]
  FAN --> D2[Isolated SRT CBR pipeline]
  CTL[bme-control] <-->|status, commands| PGM
```

Details in [docs/architecture.md](docs/architecture.md).

## Run

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
cp .env.example .env     # then fill in real endpoints, keys, and BME_API_TOKEN
docker compose -f docker/compose.example.yml --env-file .env up -d
```

A single engine without Docker: `bme-engine run config.yaml` (API on `127.0.0.1:9100`).

## Quick validation (local / CI)

```bash
# Rust workspace (requires Rust stable)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p bme-engine -- validate config/examples/program-4x-8ch-cbr.yaml
cargo run -p bme-engine -- plan config/examples/program-4x-8ch-cbr.yaml

# Analyzer unit tests
pytest -q poc tests
```

The workspace needs the GStreamer ≥ 1.24 development packages. The end-to-end suite and the benchmark run in the QA image:

```bash
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .
docker run --rm broadcast-multiencoder:qa python3 tests/e2e/run.py --encoder x264
docker run --rm broadcast-multiencoder:qa python3 tests/e2e/bench.py --engines 4
```

## Documentation

- **[Technical audit, December 2026](docs/audit-2026-12.md)**: findings, fixes, measurements, open items
- [Consolidated Requirements](docs/requirements.md) · [Development Plan & Evidence](docs/plan.md) · [CHANGELOG](CHANGELOG.md)
- [Architecture](docs/architecture.md) · [ADR 0001: Media Engine](docs/adr/0001-media-engine.md) · [ADR 0002: Live Engine](docs/adr/0002-live-engine-architecture.md)
- Research: [Ada vs. Blackwell & DeckLink](docs/research/ada-vs-blackwell-decklink.md) · [NVENC & Docker](docs/research/nvenc-docker.md) · [Inputs](docs/research/inputs.md) · [libobs](docs/research/libobs.md) · [Licenses](docs/research/licenses.md)
- Subsystem guides: [Audio matrix](docs/audio-matrix.md) · [SRT/RTMP outputs](docs/outputs-srt-rtmp.md) · [Contingency](docs/contingency.md) · [Qualification bench E1–E4](bench/README.md) · [Risks](docs/risks.md)

## Contributing

Contributions are welcome, and so are test reports from real hardware: DeckLink, Blackwell GPUs, and real SRT receivers are exactly what is missing. Start with [CONTRIBUTING.md](CONTRIBUTING.md).

## Security & Licensing

- Free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License**, version 2 or (at your option) any later version ([LICENSE](LICENSE)). It comes with no warranty. If you distribute a modified version, you must offer its source code under the same license.
- Third-party components: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- RTMP stream keys, SRT passphrases, and `.env` files are **never** committed; YAML configs accept only uppercase `*_env` variable names, and logs/API errors enforce fail-closed redaction.
