# Changelog

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org/).

## [Unreleased]

### Added
- **Dual open-source licensing (`Apache-2.0 OR MIT`)** with `LICENSE-APACHE`, `LICENSE-MIT`, `THIRD_PARTY_NOTICES.md`, `deny.toml` (`cargo-deny`), and an automated Zero-GPL build gate in `docker/Dockerfile.engine`.
- **Rust workspace (`v0.2.0-dev`):**
  - `crates/core`: 4 architectural contracts (`IngestAdapter`, `VideoGraph`, `AudioBus`, `DestinationSink`), `DelayController` + `delay.rs` (bounded independent video/audio delays `0..=10000 ms`), typed YAML validation (`ProgramConfig`), strict CBR separation between elementary `bitrate_kbps` and MPEG-TS `transport_bitrate_kbps` (with ≥5% TS overhead check), `ChromaSubsampling` (`yuv420`/`yuv422`/`yuv444`), fail-closed secret redaction, and SRT/RTMP URI guards (17 unit tests).
  - `crates/engine`: `bme-engine` CLI (`validate` and `plan` subcommands with structured JSON output).
  - `crates/control`: `bme-control` Axum HTTP/WebSocket API (`/healthz`, `/api/v1/programs`, `start`/`stop`, `contingency`, `PATCH /delays`, per-destination control, `PATCH /audio/matrix`, `POST /api/v1/internal/programs/{id}/telemetry`, `/api/v1/events` WebSocket, and `/metrics` Prometheus exposition; 9 unit + integration tests).
- **Stage 7 — Input Keep-Alive (`poc/04-keepalive/`):** GStreamer `fallbackswitch` + `audiomixer` PoC, pure-Python 33-bit PTS continuity & transition validator (`pts_continuity.py`, 13 unit tests), and `run_stage7.sh` proven on CPU CI across 5 s and 15 s outages with **0 backward PTS jumps**.
- **Operational baseline config & 4-program Docker Compose:** `config/examples/program-4x-8ch-cbr.yaml` (8 discrete channels, independent delays, CBR video vs. transport bitrate) and 4-container `docker/compose.example.yml` (`pgm1..pgm4` + `bme-control`).
- **Hardware qualification bench (`bench/`):** `host_preflight.sh` (Proxmox/VFIO, Ada vs. Blackwell detection, DeckLink count, `cgroupfs`, UDP buffers), `e1_nvenc_sessions.sh` (CBR sessions + `--probe-interlaced`), `e2_hdr_color_vui.sh`, `e3_soak_failover.sh`, and `e4_obs_vmaf_compare.sh` (CBR quality vs. OBS reference).
- **Daily periodic regression CI (`.github/workflows/periodic-tests.yml`):** scheduled at `06:00 UTC` + `workflow_dispatch` covering RustSec/Zero-GPL audit, `--no-cache` Ubuntu 26.04 production image build, 16ch FFT, and 15 s Stage 7 outage.
- **Documentation & Handoff:** full English translation of the repository, `docs/research/ada-vs-blackwell-decklink.md`, ADR 0001 Addenda 2 & 3, and `docs/HANDOFF_OPUS.md`.

### Fixed
- **Production Zero-GPL compliance:** stripped GPL `libgstx265.so` bundled inside Ubuntu 26.04's `gstreamer1.0-plugins-bad` before running the automated build gate.
- **`srtsink` 100% CPU spin & URI safety:** enforced `wait-for-connection=true`, leaky `srt_queue`, SRT URI validation, and fail-closed secret redaction in `poc/03-destinations/destination_safety.py`.
- **Stage 7 audio backward PTS jumps (`-21.3 ms`):** replaced `audiorate` with `audiomixer` (`latency=40ms`, LGPL) downstream of `fallbackswitch` so pad-switch `SEGMENT` events no longer drain `avenc_aac` and emit negative-offset priming frames.
- **`bme-control` state & Prometheus consistency:** `stop_program` now resets `ingest_health` and `liveness`; Prometheus `bme_destination_state` now emits explicit `0`/`1` gauges across all 5 states so stale labels never linger after transitions.
- **`bench/e1_nvenc_sessions.sh` `dmon` parsing:** dynamically resolves `enc` and `fb` (VRAM MB) columns from the `nvidia-smi dmon` header instead of a hardcoded column index.

### Known limitations (`v0.2.0-dev`)
- `bme-engine` does not yet run a live GStreamer pipeline (currently CLI `validate`/`plan`; live GStreamer runs in Python PoCs 01–04).
- `bme-control` defaults to `Simulated` execution mode until a live engine pushes heartbeats to `/api/v1/internal/programs/{id}/telemetry`.
- **Zero GPU/SDI hardware benchmarks executed yet** (`bench/e1..e4` are scripted and syntax-checked only).
- Ada Lovelace (RTX 4070 Ti) lacks native hardware interlaced H.264 NVENC and 4:2:2 NVENC; empirical `--probe-interlaced` testing on the Proxmox VM is required before finalizing the 1080i Ada strategy.

## [0.1.0] - 2026-10-30 (pre-release)

First functional proof validated on CPU (Phase 1, Stages 3–6). Not a finished product: reproducible feasibility proofs for the media engine.

### Changed
- `measure_sync.py` now measures per field on interlaced video; `verify_cadence.py` handles 33-bit PTS wraparound and supports configurable tolerance.
- Scope split into two phases: Phase 1 uses stereo with a common mix and input keep-alive; 16 discrete channels with per-destination mixing and the "Be Right Back" slate become Phase 2 targets.

### Added
- Initial repository structure, consolidated requirements, staged development plan, risk register, and ADR 0001 (proposal).
- Technical research: `libobs` 33.0.1 audio limits, inputs, NVENC/Docker, and licensing.
- PoC 03 (Stage 6): each destination in its own pipeline, with exponential-backoff reconnection, keyframe-aligned recovery, and state tracking based on sink statistics; tested against server drop, recovery, and freeze.
- PoC 03 (Stage 5): single encode shared across 2 RTMP + 1 SRT destinations, with bit-exact video packet verification across outputs.
- PoC 02: SRT ingest with explicit PID-to-channel mapping, sync markers, and A/V sync measurement tool.
- PoC 01: synthetic 1080p59.94 / 1080i59.94 source with 16 identifiable tones and channel analyzer.

### Known limitations (0.1.0)
- CPU only (`x264`). NVENC, concurrent GPU sessions, and visual quality vs. OBS are **not yet validated** (no NVIDIA host available).
- No input keep-alive, no API/UI, and no simultaneous 2-program execution yet.
- Test runs up to 30 s, single host, without simulated packet loss.
- 1080i: A/V offset shifts by one field during longer runs (still within 1 frame); root cause under investigation.
