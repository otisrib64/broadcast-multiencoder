# broadcast-multiencoder

Open-source (`Apache-2.0 OR MIT`, Zero-GPL production image) multichannel broadcast encoder for Linux built on **Rust + GStreamer ≥ 1.28**: runs **one isolated Docker container per program**, ingests SRT (and planned Blackmagic DeckLink SDI), processes video + discrete audio channels (`channel-mask=0`), supports independent configurable A/V delays and strict CBR (distinct elementary video bitrate vs. MPEG-TS transport muxrate), and delivers to isolated **SRT** and **RTMP** destinations with input keep-alive and centralized API/Prometheus control.

> **Handoff for Opus 5.6 / Technical Review:** see [docs/HANDOFF_OPUS.md](docs/HANDOFF_OPUS.md) for a complete, brutally honest status matrix separating CPU-proven features, simulated control-plane code, and unvalidated hardware items.

## Current status (`v0.2.0-dev` — CPU CI verified; GPU/SDI hardware pending)

| Area | Status | Evidence / Notes |
|---|---|---|
| Dual license (`Apache-2.0 OR MIT`) + Zero-GPL gates | ✅ Enforced in CI | `cargo-deny` (`deny.toml`) + `Dockerfile.engine` Zero-GPL build gate |
| Rust core contracts, YAML validator, delay & CBR/transport split | ✅ Tested (17 tests) | `crates/core`: validates 8ch CBR baseline, rejects `1080i+HDR`, literal secrets, undersized TS muxrate |
| Control API (`bme-control`: Axum REST, WebSocket, Prometheus, `/healthz`) | ✅ Tested (9 tests) | Simulated mode + `/api/v1/internal/programs/{id}/telemetry` ingest ready for live engine |
| Production Docker image (`Dockerfile.engine`, Ubuntu 26.04 + Rust + `fallbackswitch`) | ✅ Built & gated in CI | Multi-stage Rust binaries + GStreamer ≥ 1.28 + `BME_REQUIRE_GPU=1` fail-fast gate |
| PoC 01–03 (Stages 3–6): 16ch FFT, SRT A/V sync, shared encode, isolated reconnect | ✅ Proven on CPU | 1080p & 1080i validated on CPU (`x264enc`) |
| PoC 04 (Stage 7): Input keep-alive (`fallbackswitch` + `audiomixer`) | ✅ Proven on CPU CI | **0 backward PTS jumps** across 5 s CI outage and 15 s daily periodic outage |
| Daily periodic regression CI (`periodic-tests.yml`, 06:00 UTC) | ✅ Active & green | RustSec audit, `--no-cache` Ubuntu 26.04 Zero-GPL build, 16ch FFT, 15 s Stage 7 outage |
| Live Rust `bme-engine` ↔ GStreamer pipeline wiring | ⬜ Next engineering step | Currently CLI `validate`/`plan` only; real pipeline runs live in Python PoCs |
| Hardware validation (Proxmox VM, RTX 4070 Ti Ada / Blackwell, DeckLink Duo 2) | ⏸ Blocked on hardware | Scripts ready in `bench/e1..e4`; **zero GPU/SDI claims until measured** |

## Operational baseline (initial targets, not architectural ceilings)

- **4 simultaneous independent encoders** (1 container per program; topology scales to 8+ containers).
- **8 discrete audio channels per program** (48 kHz unpositioned bus; schema/bus scales to 16–64 channels).
- **1080i and 1080p** without mandatory conversions (explicit `interlaced: preserve | deinterlace`; see [Ada vs. Blackwell research](docs/research/ada-vs-blackwell-decklink.md) for Ada's lack of native field NVENC).
- **Independent configurable video and audio delays** (`0..=10000 ms`, bounded queues).
- **CBR** explicitly separating elementary video bitrate (`video_profiles[].bitrate_kbps`) and MPEG-TS transport bitrate (`destinations[].transport_bitrate_kbps`).
- **OBS-comparable CBR visual quality**, measured via `bench/e4_obs_vmaf_compare.sh` (PSNR/SSIM/VMAF).
- **SRT and RTMP outputs** with automatic exponential-backoff reconnection and failure isolation.
- **Reference lab environment:** Ubuntu Server 26.04 LTS in a Proxmox VM with RTX 4070 Ti 12 GB (Ada Lovelace) GPU passthrough and Blackmagic DeckLink Duo 2 (expansion: Blackwell + DeckLink Quad 2).

HDR, 4K UHD, and ST 2110 are deprioritized for this milestone while their contracts remain intact in `crates/core`.

## Architecture

```mermaid
flowchart LR
  IN[SRT / DeckLink SDI Input] --> FB{Keep-Alive / Contingency<br/>fallbackswitch}
  SLATE[Black or Slate + Silence] --> FB
  FB --> VD[Video Delay Queue] --> V[Video Graph: explicit caps -> NVENC CBR]
  FB --> AM[audiomixer] --> AD[Audio Delay Queue] --> A[Discrete Audio Bus 8..64ch]
  V --> TEE((Shared Encode Fan-out))
  A --> MX1[Dest A Mix] --> D1[Isolated RTMP Pipeline]
  A --> MX2[Dest B 8ch/16ch] --> D2[Isolated SRT CBR TS Pipeline]
  TEE --> D1 & D2
  CTL[bme-control Axum API / WS / Prometheus] -. telemetry & commands .- D1 & D2
```

## Quick validation (local / CI)

```bash
# Rust workspace (requires Rust stable)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p bme-engine -- validate config/examples/program-4x-8ch-cbr.yaml
cargo run -p bme-engine -- plan config/examples/program-4x-8ch-cbr.yaml

# Python PoC & validator unit tests
pytest -q poc
bash -n docker/entrypoint.sh bench/*.sh poc/*/*.sh
```

## Documentation

- **[Handoff for Opus 5.6 (Full Technical Audit)](docs/HANDOFF_OPUS.md)**
- [Consolidated Requirements](docs/requirements.md) · [Development Plan & Evidence](docs/plan.md) · [CHANGELOG](CHANGELOG.md)
- [Architecture](docs/architecture.md) · [ADR 0001: Media Engine (+ Addenda 1–3)](docs/adr/0001-media-engine.md)
- Research: [Ada vs. Blackwell & DeckLink](docs/research/ada-vs-blackwell-decklink.md) · [NVENC & Docker](docs/research/nvenc-docker.md) · [Inputs](docs/research/inputs.md) · [libobs](docs/research/libobs.md) · [Licenses](docs/research/licenses.md)
- Subsystem guides: [Audio matrix](docs/audio-matrix.md) · [SRT/RTMP outputs](docs/outputs-srt-rtmp.md) · [Contingency](docs/contingency.md) · [Qualification bench E1–E4](bench/README.md) · [Risks](docs/risks.md)

## Security & Licensing

- Dual-licensed under **`Apache-2.0 OR MIT`** ([LICENSE-APACHE](LICENSE-APACHE), [LICENSE-MIT](LICENSE-MIT), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)).
- RTMP stream keys, SRT passphrases, and `.env` files are **never** committed; YAML configs accept only uppercase `*_env` variable names, and logs/API errors enforce fail-closed redaction.
