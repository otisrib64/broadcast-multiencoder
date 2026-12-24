> **Historical record.** This is the state handed over before the December 2026 audit. The result is in [audit-2026-12.md](audit-2026-12.md); where they differ, the audit is right.

# Technical Handoff for Opus 5.6 — `broadcast-multiencoder`

- **Prepared:** 2026-12-23
- **Repository:** `https://github.com/otisrib64/broadcast-multiencoder` (default branch: `main`, `GPL-2.0-or-later` since 2026-12-23)
- **Purpose:** Give Opus 5.6 an accurate, unvarnished engineering baseline so it can focus directly on the hardest systems/media problems (live Rust ↔ GStreamer runtime, real CBR/T-STD tuning, Ada vs. Blackwell 1080i strategy, and Proxmox GPU/DeckLink qualification) without rediscovering the codebase or trusting unverified claims.

---

## 1. Real State of the Project (Truth Matrix)

Do **not** assume anything below is hardware-proven unless explicitly marked so.

| Capability / Component | Reality Status | Where It Lives | Verification Level |
|---|---|---|---|
| Dual license (`Apache-2.0 OR MIT`) & Zero-GPL Rust gate | **Implemented & enforced** | `LICENSE-*`, `THIRD_PARTY_NOTICES.md`, `deny.toml` | ✅ Verified in CI (`cargo-deny check licenses advisories sources`) |
| Zero-GPL Production Docker image (Ubuntu 26.04, GStreamer ≥ 1.28, `fallbackswitch`, Rust binaries) | **Implemented & enforced** | `docker/Dockerfile.engine`, `docker/entrypoint.sh` | ✅ Built & gated in CI (strips GPL `libgstx265.so`; verifies `bme-engine`, `bme-control`, `fallbackswitch`, and `BME_REQUIRE_GPU=1` fail-fast) |
| Typed YAML config validation, 4 architectural contracts, delay planner, CBR video vs. transport bitrate check, secret redaction, SRT/RTMP URI guards | **Implemented & unit-tested** | `crates/core/src/{config,contracts,delay,error,redaction,srt_uri}.rs` | ✅ 17 unit tests + `clippy -D warnings` + `bme-engine validate` on both example YAMLs |
| `bme-engine` CLI (`validate`, `plan`) | **Implemented (CLI only)** | `crates/engine/src/main.rs` | ✅ 2 unit tests; **does NOT execute a GStreamer pipeline yet** |
| `bme-control` HTTP/WS API, Prometheus `/metrics`, `/healthz`, `/delays`, `/audio/matrix`, internal telemetry ingest | **Implemented & tested (Control Plane only)** | `crates/control/src/{api,state,metrics,lib,main}.rs` | ✅ 9 unit/integration tests; **runs in `Simulated` mode until wired to live engine** (commands do NOT yet dispatch to containers) |
| Stage 3 (1080p/1080i 16ch discrete tones + FFT analyzer) | **Proven on CPU (`x264enc`)** | `poc/01-synthetic/`, `poc/tools/analyze_channels.py` | ✅ Continuously verified in CI (`ci.yml` + `periodic-tests.yml`) |
| Stage 4 (SRT 16ch ingest, PID map, AAC priming fix, A/V sync < 0.5 frame) | **Proven on CPU (`x264enc`)** | `poc/02-srt/` | ✅ Validated locally on CPU (`1080p` 3/3, `1080i` 2/2); unit tests run in CI |
| Stage 5 (Single encode shared across 2 RTMP + 1 SRT, 100% bit-exact video) | **Proven on CPU (`x264enc`)** | `poc/03-destinations/` | ✅ Validated locally on CPU (MediaMTX) |
| Stage 6 (Isolated per-destination pipelines, leaky queues, backoff reconnect, `srtsink` spin fix) | **Proven on CPU (`x264enc`)** | `poc/03-destinations/{destination,destination_safety,multidestination}.py` | ✅ Validated locally on CPU; safety/redaction unit tests run in CI |
| Stage 7 (Input Keep-Alive via `fallbackswitch` + `audiomixer`, monotonic PTS) | **Proven on CPU CI (MPEG-TS file)** | `poc/04-keepalive/` | ✅ Verified in CI: 5 s outage (`ci.yml`) & 15 s outage (`periodic-tests.yml`), **0 backward PTS jumps**; **NOT yet tested for 60 s against live RTMP** |
| Daily periodic regression CI (RustSec, `--no-cache` Ubuntu 26.04, 16ch FFT, 15 s Stage 7) | **Active & green** | `.github/workflows/periodic-tests.yml` | ✅ Verified via `workflow_dispatch` (run `#51397723895`, 3/3 green) |
| 4-program isolated Docker Compose template (`pgm1..pgm4` + `bme-control`) | **Drafted (not runtime-tested as live stack)** | `docker/compose.example.yml`, `.env.example` | ⚠️ Config structure only; awaits live `bme-engine` command + GPU host |
| GPU / SDI Hardware Qualification (`E1` NVENC 4×/8× + interlace probe, `E2` CUDA/VUI, `E3` DeckLink + 27 h soak, `E4` CBR vs. OBS VMAF/PSNR/SSIM) | **Scripted only (`bash -n` checked)** | `bench/{host_preflight,e1..e4}*.sh` | ⏸ **ZERO real hardware runs executed yet** (no Proxmox RTX 4070 Ti / DeckLink VM yet) |
| Live Rust `gstreamer-rs` pipeline + command dispatch + dynamic A/V delay nodes + Web UI | **Not yet implemented** | — | ⬜ Primary engineering work for Opus 5.6 |

---

## 2. Updated Operational Targets & Reference Hardware

Operational targets incorporated into `docs/requirements.md`, `docs/plan.md`, `docs/adr/0001-media-engine.md` (Addendum 3), and `config/examples/program-4x-8ch-cbr.yaml`:

- **4 simultaneous independent encoders** (initial target; architecture scales to 8+ containers).
- **8 discrete audio channels per program** (initial target; `AudioBusSpec` and validation scale up to 64 channels).
- **1080i and 1080p** without mandatory conversions (`interlaced: preserve | deinterlace` is always explicit).
- **Independent configurable video and audio delays** (`delays.video_ms`, `delays.audio_ms`, bounded `0..=10000 ms`).
- **Strict CBR** explicitly separating elementary video bitrate (`video_profiles[].bitrate_kbps` + optional `vbv_buffer_ms`) from MPEG-TS transport muxrate (`destinations[].transport_bitrate_kbps`, validated ≥ `1.05 * (video + audio)` and restricted to MPEG-TS/SRT destinations).
- **OBS-comparable CBR image quality** measured via PSNR/SSIM/VMAF (`bench/e4_obs_vmaf_compare.sh`).
- **SRT and RTMP outputs** with automatic reconnection and per-destination failure isolation.
- **1 Docker container per program** sharing the host GPU (`deploy.resources.reservations.devices`, `cap_drop: [ALL]`, `no-new-privileges:true`, no `--privileged`).
- **Reference lab target:** Ubuntu Server 26.04 LTS inside a **Proxmox Linux VM** with PCIe VFIO GPU passthrough (**RTX 4070 Ti 12 GB — Ada Lovelace**) and **Blackmagic DeckLink Duo 2** (4× 3G-SDI), with expansion planned for **Blackwell** + **DeckLink Quad 2** (8× 3G-SDI).
- **Deprioritized (architecturally preserved):** HDR (`BT.2100 HLG/PQ`), 4K UHD, and ST 2110.

---

## 3. Changes Implemented Leading Into This Handoff

### Prior verified milestones on `main`
- **Step 0 (`7a69307`, `1d11c4c`, `1826ef2`):** Dual `Apache-2.0 OR MIT` license, full English translation, Zero-GPL production `Dockerfile.engine` vs. `Dockerfile.qa`, `srtsink` CPU spin fix & URI/redaction guards, initial `bench/e1..e3`.
- **Step 1A (`b042b9e`):** Rust Cargo workspace (`crates/core`, `crates/engine`), 4 architectural traits, YAML validator, `deny.toml` Zero-GPL gate.
- **Step 1B (`79b30c3`):** `crates/control` Axum REST/WebSocket/Prometheus API.
- **Stage 7 + Periodic CI (`c9e326c`, `a9cf64c`, `9595bf4`, `24f5f15`):** `poc/04-keepalive/` (`fallbackswitch` + `audiomixer`), multi-stage Rust build in `Dockerfile.engine` + `gstreamer1.0-fallbackswitch`, daily `.github/workflows/periodic-tests.yml`.

### Handoff preparation branches merged into `main`
1. **`feat/config-delays-cbr-and-control-metrics`** (merged via `--no-ff` after passing all Rust tests):
   - `9e85faa` `feat(core): add delay module, cbr video/transport split, and 8ch baseline`
     - Added `crates/core/src/delay.rs` (`DelayConfig`, `DelayPlan`, `validate_delays`, `MAX_DELAY_MS = 10_000`, queue headroom calculation).
     - Typed `RateControlMode` (`cbr`/`vbr`/`cqp`), `ChromaSubsampling` (`yuv420`/`yuv422`/`yuv444`), optional `vbv_buffer_ms`, and `DestinationConfig.transport_bitrate_kbps` with 5% MPEG-TS overhead validation.
     - Added `ExecutionMode`, `ProgramTelemetryReport`, `DelayController`, and `config/examples/program-4x-8ch-cbr.yaml`.
   - `af72561` `feat(control): add delay api, telemetry ingest, healthz, and metric fixes`
     - Added `GET /healthz`, `PATCH /api/v1/programs/{id}/delays`, and `POST /api/v1/internal/programs/{id}/telemetry` (promoting `Simulated` → `LiveEngine` with automatic secret redaction on destination errors).
     - Fixed `stop_program` state consistency (resets `ingest_health` and `liveness`).
     - Fixed Prometheus `bme_destination_state` to emit explicit `0`/`1` across all 5 states so stale labels never persist; added `bme_program_ingest_locked`, `bme_program_{video,audio}_delay_ms`, `bme_destination_{video,transport}_bitrate_kbps`.
     - Expanded `bme-engine plan` output to report delay queue sizing and separate video/audio/transport bitrates.
2. **`feat/docker-4x-programs-and-bench-rtx4070ti`** (merged via `--no-ff` after passing `bash -n`):
   - `c960bae` `feat(bench): add 4-program compose, obs cbr quality harness, and fix e1 dmon parsing`
     - Updated `docker/compose.example.yml` (`pgm1..pgm4` + `control` + optional `mediamtx`) and `.env.example`.
     - Enhanced `bench/host_preflight.sh` (Proxmox/KVM detection, Ada vs. Blackwell warning, PCIe link gen/width, DeckLink connector count, host GStreamer check).
     - Fixed `bench/e1_nvenc_sessions.sh` (`nvidia-smi dmon` header-driven column lookup for `enc` and `fb`, encoder auto-detection, `--sessions 4` default, `--probe-interlaced`).
     - Added `bench/e4_obs_vmaf_compare.sh` (CBR PSNR/SSIM comparison + video vs. transport bitrate check) and wired `program-4x-8ch-cbr.yaml` validation into `ci.yml` and `periodic-tests.yml`.
3. **`docs/roadmap-hardware-and-opus-handoff`** (this handoff branch, merged into `main` after full CI verification):
   - Added `docs/research/ada-vs-blackwell-decklink.md` and `docs/HANDOFF_OPUS.md`.
   - Updated `README.md`, `CHANGELOG.md`, `docs/requirements.md`, `docs/plan.md`, `docs/risks.md`, and `docs/adr/0001-media-engine.md` (Addendum 3).

---

## 4. Test Results & CI Evidence

### Local verification (macOS arm64; no Docker / `clippy` / `cargo-deny` installed locally)
- `cargo fmt --all -- --check`: ✅ PASS
- `RUSTFLAGS="-D warnings" cargo test --workspace`: ✅ **28/28 passed** (`bme-core`: 17, `bme-engine`: 2, `bme-control`: 9)
- `bme-engine validate` on `program-example.yaml` and `program-4x-8ch-cbr.yaml`: ✅ PASS
- `.venv/bin/pytest -q poc`: ✅ **60 passed, 1 skipped** (`test_destination.py` skipped locally because `gi`/GStreamer runs inside the Linux QA container, where all 61 pass)
- `bash -n docker/entrypoint.sh bench/*.sh poc/*/*.sh`: ✅ PASS

### GitHub Actions CI (Linux `ubuntu-24.04` runners building `ubuntu:26.04` containers)
- **`ci.yml` (verified on `main`, e.g., run `#51396896569` & `#513985...`):** 4/4 jobs green:
  - Rust workspace (`fmt`, `clippy -D warnings`, `cargo test`, `bme-engine validate`, `cargo-deny`)
  - Python unit tests + shell syntax
  - Zero-GPL production image (`Dockerfile.engine`: Rust binaries, `fallbackswitch`, `BME_REQUIRE_GPU=1` fail-fast)
  - QA E2E: PoC 01 1080p/1080i 16ch FFT + Stage 7 5 s outage:
    - Video: `366` pkts, `12.17 s`, `max_gap=33.3 ms`, **`backward_jumps=0` (`0.00 ms`)**
    - Audio: `569` pkts, `12.12 s`, `max_gap=21.3 ms`, **`backward_jumps=0` (`0.00 ms`)**
    - Transitions: `primary -> fallback -> primary` (video & audio)
- **`periodic-tests.yml` (run `#51397723895`, daily `06:00 UTC`):** 3/3 jobs green:
  - Stage 7 15 s extended outage (`450` video frames & `703` audio buffers dropped):
    - Video: `726` pkts, `24.17 s`, `max_gap=33.3 ms`, **`backward_jumps=0` (`0.00 ms`)**
    - Audio: `1132` pkts, `24.13 s`, `max_gap=21.3 ms`, **`backward_jumps=0` (`0.00 ms`)**

---

## 5. Problems Encountered and Their Evidence

1. **Ubuntu 26.04 `gstreamer1.0-plugins-bad` ships GPL `libgstx265.so`** (CI run `#51125950309`):
   - *Evidence:* Zero-GPL gate aborted build with `ERROR: prohibited GStreamer element 'x265enc' present in production image!`.
   - *Fix:* Explicit removal of `libgstx265.so`, `libgstx264.so`, and `libgstfdkaac.so` in `docker/Dockerfile.engine` prior to running the gate (`1826ef2`).
2. **Stage 7 `fallbackswitch` caused `-16 ms` / `-21.07 ms` backward audio PTS jumps** (CI runs `#51394789438` & `#51395871536`):
   - *Evidence:* Video passed with `0` backward jumps, while audio failed with `backward_jumps=1 (worst=16.00ms)` under default `audiorate` (`tolerance=40ms`) and `backward_jumps=2 (worst=21.07ms)` under `audiorate tolerance=0` (`audiorate_drop=0`).
   - *Root cause:* `fallbackswitch` re-emits a downstream `SEGMENT` event on every pad switch (`primary -> fallback -> primary`). `avenc_aac` drained and re-initialized on each `SEGMENT`, emitting a `-1024 sample` (`-21.33 ms`) AAC priming frame.
   - *Fix:* Replaced `audiorate` with `audiomixer` (`latency=40ms`, LGPL) downstream of `fallbackswitch` (`9595bf4`). `audiomixer` maps every pad switch onto one continuous running-time sample grid and emits a single unbroken `SEGMENT`, eliminating backward jumps completely (`0.00 ms`).
3. **`bench/e1_nvenc_sessions.sh` hardcoded wrong `nvidia-smi dmon` column (`$6`):**
   - *Evidence:* `nvidia-smi dmon -s pucm` emits `# gpu pwr gtemp mtemp sm mem enc dec ...`, so `$6` was `mem`, not `enc`.
   - *Fix:* Replaced with header-driven `awk` column lookup for both `enc` and `fb` (VRAM MB) (`c960bae`).
4. **`bme-control` state and Prometheus gauge drift:**
   - *Evidence:* `stop_program` previously left `ingest_health = Locked`, and `bme_destination_state` only emitted the active label (`1`), leaving previously active states stuck at `1` in Prometheus scrapes.
   - *Fix:* Reset `ingest_health` + `liveness` on stop and emit explicit `0`/`1` across all 5 states (`af72561`).

---

## 6. Problems NOT Solved / Open Limitations (Honest Disclosure)

1. **No live Rust GStreamer pipeline yet:** `crates/engine` is currently a config validator/planner CLI (`validate`/`plan`). The `gstreamer-rs` crates are **not** yet in `Cargo.toml`, and `bme-control` commands (`start`/`stop`/`contingency`/`delays`/`destinations`) do **not** yet dispatch RPC/HTTP calls to running `bme-engine` containers.
2. **Ada Lovelace (RTX 4070 Ti) 1080i silicon gap vs. Zero-GPL constraint:**
   - Ada Lovelace NVENC dropped hardware field/interlaced encoding (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0`) and lacks native 4:2:2 NVENC.
   - Our Zero-GPL production image prohibits `x264enc`.
   - Therefore, **native 1080i preservation on RTX 4070 Ti currently has no proven Zero-GPL hardware encode path**. Opus 5.6 must run `./bench/e1_nvenc_sessions.sh --probe-interlaced` on the Proxmox VM and guide an explicit decision (explicit GPU deinterlace on Ada vs. Blackwell SDK 13.0 + GStreamer `nvcodec` validation vs. alternate architecture).
3. **Blackwell GStreamer `nvcodec` exposure unverified:** While NVIDIA Video Codec SDK 13.0 Release Notes announce H.264 interlaced and H.264/HEVC 4:2:2 encode/decode on Blackwell, we have **not** verified whether Ubuntu 26.04's GStreamer `nvcodec` (`gst-plugins-bad`) exposes those SDK 13.0 capabilities yet.
4. **1080i one-field (~16.7 ms) phase drift in PoC 03:** Observed mid-way through 30 s 1080i runs (stayed within 1 frame); suspected test sender `interlace` field-phase slip, still unconfirmed on raw sender capture.
5. **Stage 7 not yet tested against live 60 s RTMP MediaMTX drop:** CI proves 5 s and 15 s outages into MPEG-TS (`filesink`), not a 60 s drop with live RTMP/SRT socket keep-alive.
6. **Zero real hardware benchmarks executed:** `bench/host_preflight.sh` and `bench/e1..e4` have only been `bash -n` syntax-checked. In particular, verify `bench/e2_hdr_color_vui.sh`'s `b-frames=0` property on `nvcudah264enc` vs. `bframes=0` on `nvh265enc` against real `gst-inspect-1.0` on the GPU host!
7. **Unauthenticated control & internal telemetry endpoints:** `bme-control` currently binds `127.0.0.1:8080` (default) without auth middleware; `/api/v1/internal/programs/{id}/telemetry` must be isolated on an internal Docker network or protected with a shared bearer token before any multi-host or LAN exposure.

---

## 7. Highest-Complexity Technical Areas for Opus 5.6

1. **Porting PoC 02–04 GStreamer mechanics into Rust (`crates/engine` + `gstreamer-rs`):**
   - Preserving exact isolated per-destination pipeline handoff (`appsink` non-blocking → `appsrc` with `handle-segment-change=true`, leaky downstream queue, keyframe-aligned recovery, sink byte-counter liveness).
   - Implementing `fallbackswitch` + `audiomixer` + dynamic `audiomixmatrix` (8→64 discrete channels, `channel-mask=0`, click-free gain ramps) + independent video/audio delay queues (`min-threshold-time` / `max-size-time`) without introducing deadlocks or clock-skew regressions.
   - Safe dynamic pad/branch teardown (`StromBranchGuard` pattern) without blocking the GStreamer streaming thread or hanging on EOS/reconnect.
2. **Strict Broadcast CBR (Elementary Video Bitrate vs. MPEG-TS Transport Muxrate):**
   - Tuning NVENC CBR (`rc-mode=cbr`, VBV/HRD buffer, strict bitrate adherence, spatial/temporal AQ, multipass, B-frames, GOP/IDR alignment) to match OBS visual quality (`bench/e4_obs_vmaf_compare.sh`) **while** driving `mpegtsmux bitrate=<transport_bps>` with clean PCR intervals, zero T-STD underflow/overflow, and SRT latency stability.
3. **1080i + 4:2:2 Strategy across Ada Lovelace (RTX 4070 Ti) and Future Blackwell:**
   - Resolving the Ada interlaced NVENC limitation cleanly without hidden conversions, and verifying 4:2:2 SDI ingest (`UYVY`/`v210` from DeckLink Duo 2) → explicit CUDA color-preserving conversion on Ada vs. native 4:2:2 on Blackwell.
4. **Live Reconfigurable Independent A/V Delays:**
   - Applying startup delays via bounded queues is straightforward; changing `delays.video_ms` / `delays.audio_ms` **live on-air** without audio clicks, `avenc_aac` priming backward PTS jumps, or frame drops requires careful GStreamer pad-offset/queue-draining design (note: Stage 4 proved naive `Pad.set_offset` pre-mux destabilizes `mpegtsmux`!).
5. **Control ↔ Engine Split Across 1-Container-Per-Program Topology:**
   - Deciding clean IPC between `bme-control` and 4+ independent `bme-engine` containers (e.g., per-engine local HTTP command API + push telemetry heartbeats to `bme-control`, with stale-heartbeat watchdog so crashed engines cannot report green!).

---

## 8. Architectural Risks & Potential Technical Debt

- **Dual Python/Rust surface area:** `poc/01..04` (Python PyGObject) currently carries the working GStreamer logic while `crates/` carries the production contracts/control plane. `docker/Dockerfile.engine` still copies `poc/` into `/app/poc/` — remove `COPY poc/` from `Dockerfile.engine` as soon as `bme-engine` owns the live GStreamer pipeline so the production image shrinks and drops the `python3-gi` runtime dependency.
- **No persistence in `ControlStore`:** Live API mutations (`delays`, `audio_matrix`, `contingency`) live in memory and reset on `bme-control` restart; add atomic YAML/JSON state persistence or explicit declarative reconciliation.
- **Control-plane stale telemetry risk:** `apply_telemetry` flips a program to `LiveEngine`, but if an engine container freezes/OOMs silently, `bme-control` does not yet expire stale heartbeats (`last_seen_at` TTL watchdog needed so `bme_program_running` / `ingest_health` degrade automatically!).
- **CI runner vs. host GStreamer version drift:** Ubuntu 26.04 packages are still moving until final LTS stabilization; `periodic-tests.yml` (`--no-cache` daily) actively monitors this, so keep watching for upstream `gstreamer1.0-plugins-bad` GPL plugin regressions.

---

## 9. Recommended Priorities for Opus 5.6

| Priority | Workstream | Concrete Acceptance Criteria |
|---|---|---|
| **P0** | **Wire `crates/engine` to live `gstreamer-rs` pipeline (CPU-testable in CI first)** | `bme-engine run <config.yaml>` executes a real GStreamer pipeline honoring `ProgramConfig` (SRT ingest, `fallbackswitch` + `audiomixer`, independent delay queues, 8ch discrete `audiomixmatrix`, CBR video + MPEG-TS `bitrate` muxrate, isolated `appsink→appsrc` RTMP/SRT sinks), pushes heartbeats to `bme-control`, and accepts live control commands. |
| **P1** | **Prove Stage 8 (4 concurrent isolated containers + `bme-control`) in CI/Linux** | 4 containers (`pgm1..pgm4`) run concurrently; restarting/stopping 1 container causes zero drops on the other 3; `bme-control` reflects real `LiveEngine` telemetry + stale-heartbeat expiration; verify live 60 s keep-alive against MediaMTX RTMP. |
| **P2** | **Execute hardware qualification (`bench/host_preflight.sh`, `E1–E4`) on Proxmox Ubuntu 26.04 VM (RTX 4070 Ti + DeckLink Duo 2)** | Empirical results recorded in `docs/plan.md`: 4× & 8× CBR NVENC `% enc`/VRAM, `--probe-interlaced` outcome & Ada 1080i policy decision, CBR PSNR/SSIM/VMAF parity vs. OBS, DeckLink Duo 2 non-privileged capture, and 27 h soak across 33-bit PTS rollover. |
| **P3** | **Production hardening & minimal Web UI / Companion module** | Remove Python/`poc/` from `Dockerfile.engine`, add control API auth/network boundary, persist runtime delay/matrix overrides, resolve PoC 03 1080i one-field phase shift, and ship minimal Web UI wired to `/api/v1/events`. |
