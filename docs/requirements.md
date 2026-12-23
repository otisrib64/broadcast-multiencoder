# Consolidated Requirements

## Glossary

| Term | Definition |
|---|---|
| **Video program** (program) | A video signal and its associated audio channels coming from one input. Unit of isolation: one process/container per program. |
| **Audio channel** | A discrete mono signal identified by input position (`1..N`) and name, with no speaker/surround semantics. |
| **Track** | An elementary audio stream inside an output container (e.g., an audio PID in MPEG-TS). A track may contain 1, 2, or N channels. |
| **Mix** | A matrix generating output channels (e.g., L/R) from input channels, with per-contribution gain and mute. |
| **Video profile** | The combination of codec, resolution, FPS, chroma, interlace policy, rate control, video bitrate, VBV buffer, preset, and GOP. Destinations sharing a profile share a single video encode. |
| **Transport bitrate (muxrate)** | Total MPEG-TS CBR bitrate (`transport_bitrate_kbps`) including video, audio, PSI/SI tables, and null-packet stuffing — explicitly distinct from elementary `video_profile.bitrate_kbps`. |
| **Destination** | An output target (protocol + endpoint + credentials) bound to a video profile and one or more audio mixes/tracks. |
| **Encoding session** | A running video or audio encoder instance. NVENC sessions are a finite GPU resource. |

## Updated Operational Baseline vs. Architectural Horizon (2026-12-23)

The minimum operational targets below define the **initial production milestone**. **4 encoders and 8 discrete audio channels are initial operational targets, NOT architectural ceilings** — all schemas, Rust contracts, audio buses (up to 64 channels), and Docker topologies preserve horizontal expansion without breaking changes.

| Initial Operational Baseline (Current Priority) | Preserved Future Expansion (Do Not Block) |
|---|---|
| **4 simultaneous independent encoders** (1 Docker container per program) | 8+ independent encoders (e.g., DeckLink Quad 2 / multi-GPU) |
| **8 discrete audio channels per program** (48 kHz unpositioned bus, per-destination mix/routing) | 16–64 discrete channels per program |
| **1080i and 1080p** without mandatory conversions (explicit `interlaced: preserve \| deinterlace`; see Ada vs. Blackwell silicon note) | 4K UHD, HDR (`BT.2100 HLG/PQ`), Blackwell native 4:2:2 |
| **Independent configurable audio and video delays** (`0..10000 ms`, bounded queues) | Frame-accurate genlock / PTP sync |
| **Strict CBR** explicitly distinguishing elementary **video bitrate** and **MPEG-TS transport bitrate** | Multi-profile ABR / dual HDR+SDR pre-encode tee |
| **OBS-comparable visual quality** measured on GPU (VMAF/PSNR/SSIM) | — |
| **SRT and RTMP outputs** with automatic reconnection and per-destination failure isolation | eRTMP (H.265/AV1), ST 2110, NDI, OMT |
| **Input keep-alive** (`fallbackswitch` + `audiomixer`) and central control API (`bme-control` for Companion / Prometheus) | Minimal Web UI, "Be Right Back" custom slate, panel preview |

HDR, 4K, and ST 2110 are **explicitly deprioritized** for the current milestone, while their configuration/contract hooks (`ColorSpace`, `InputType::St2110`, `ChromaSubsampling`) remain preserved in `bme-core`.

## Functional requirements

### Inputs
- `R-IN-1`: Extensible input architecture: SRT and SDI DeckLink Duo 2 (initial targets), scaling to DeckLink Quad 2, NDI, OMT, and ST 2110.
- `R-IN-2`: CPU validation uses synthetic sources + SRT; hardware validation uses Ubuntu Server 26.04 LTS on Proxmox VM with RTX 4070 Ti (Ada Lovelace) GPU passthrough and DeckLink Duo 2.
- `R-IN-3`: Support 1080i59.94 and 1080p59.94 while preserving cadence, field order, timestamps, and colorimetry. No mandatory or silent conversions; any deinterlacing or chroma conversion (e.g., 4:2:2→4:2:0 on Ada Lovelace) must be explicit and configurable.

### Timing & Delays
- `R-DL-1`: Independent, configurable video delay (`delays.video_ms`) and audio delay (`delays.audio_ms`) per program, bounded (`0..=10000 ms`) to prevent unbounded queue memory growth.
- `R-DL-2`: Delay configuration is validated at startup (`bme-core`) and adjustable via the control API (`PATCH /api/v1/programs/{id}/delays`) with Prometheus visibility.

### Audio (core requirement)
- `R-AU-1`: Minimum **8 discrete input channels per program** initially (architected for ≥16 and up to 64 channels), with no automatic downmix, summing, or surround conversion (`channel-mask=0`).
- `R-AU-2`: Preserve channel identity and order; allow naming, selecting, and reordering.
- `R-AU-3`: Build stereo pairs; duplicate mono to L and R; sum channels configurably.
- `R-AU-4`: Per-contribution (matrix cell) gain and mute; map arbitrary inputs to L/R of each mix.
- `R-AU-5`: Persist and restore channel maps and mixes (versioned YAML configuration).
- `R-AU-6`: Maintain tight A/V synchronization with video (< 1 frame offset before operator-configured delays).
- `R-AU-7`: Explicit gain and clipping rules; **no** compressor, loudness normalization, or limiter unless explicitly configured.
- `R-AU-8`: Each destination has its own independent mix.

### Encoding and destinations
- `R-EN-1`: Codec, resolution, FPS, chroma, interlace policy, rate control (`cbr`/`vbr`/`cqp`), elementary video bitrate, VBV buffer size, preset, tune, B-frames, and GOP configurable per profile.
- `R-EN-2`: Destinations sharing the same profile share a single video encode; audio is encoded per destination.
- `R-EN-3`: Strict **CBR** must explicitly separate elementary video bitrate (`video_profiles.<id>.bitrate_kbps`) from MPEG-TS transport CBR muxrate (`destinations[].transport_bitrate_kbps`), validating that transport bitrate exceeds video + audio + ≥5% MPEG-TS overhead.
- `R-DS-1`: Each destination has its own protocol (`srt`, `rtmp`, `ertmp`), endpoint, env-referenced credentials, bound profile and mix, state, statistics, and redacted logs.
- `R-DS-2`: Per-destination start, stop, and reconnect commands; recovery with progressive exponential backoff + jitter, starting on a keyframe.
- `R-DS-3`: Failure or slowness of one destination must never block others (isolated pipeline per destination, bounded leaky queues).
- `R-DS-4`: SRT carries discrete multichannel audio (e.g., `aac-4x2` for 8ch, `aac-8x2` for 16ch); RTMP carries one stereo mix per destination.

### Contingency & Input Keep-Alive
- `R-CT-1`: Confirmed input loss → hard cut to fallback (`fallbackswitch`: black/slate + silence) while preserving output format and strictly monotonic timestamps.
- `R-CT-2`: Detection combines input status **and** frame arrival; black video or silence alone does not prove signal loss.
- `R-CT-3`: Configurable failure-confirmation and recovery-confirmation timers (hysteresis).
- `R-CT-4`: Both manual and automatic triggering; automatic or manual return.
- `R-CT-5`: Silence during contingency (optional alternate audio).
- `R-CT-6`: Input contingency operates independently of output destination failures.

### Operations
- `R-OP-1`: Central control service (`bme-control`) manages all instances; HTTP/WS API for Bitfocus Companion; `/metrics` for Prometheus; `/healthz` health check; minimal Web UI later.
- `R-OP-2`: Closing any browser affects nothing; multiple clients observe the same live state.
- `R-OP-3`: Persistent configuration, automatic restart on crash, log rotation, and fail-closed stream-key/passphrase redaction.
- `R-OP-4`: Preferentially **one Docker container per program** with isolated config/state/logs; shared GPU with explicit device access; no `--privileged` containers by default.

## Out of initial scope
Browser Source / Chromium, text overlays, artistic transitions, slides/playlists/media players, virtual camera, screen/window/game capture, platform chat/login, replay buffer, scene editor / studio mode, Lua/Python scripting. HDR, 4K, ST 2110, and panel preview remain preserved architecturally but deprioritized for the initial operational milestone.

## Non-functional requirements
- Encoding quality comparable to an equivalent OBS CBR configuration, **measured** (VMAF/PSNR/SSIM via `bench/e4_obs_vmaf_compare.sh`) rather than assumed.
- Continuous 24/7 operation (target: 24–27 hour soak test covering 33-bit MPEG-TS PTS rollover with zero frame drops and zero memory/FD leaks).
- No per-GPU channel density or 1080i NVENC claims before running real hardware benchmarks on the target RTX 4070 Ti / Blackwell GPUs.

## Explicit hypotheses
- `H1`: Downstream SRT receivers accept MPEG-TS carrying multiple stereo AAC PIDs (`aac-4x2` for 8ch, `aac-8x2` for 16ch). SMPTE 302M PCM or multichannel AAC depends on the specific receiver.
- `H2`: Audio sample rate is 48 kHz end to end.
- `H3`: Initial hardware target is an Ubuntu Server 26.04 LTS Proxmox VM with RTX 4070 Ti 12 GB (Ada Lovelace) + DeckLink Duo 2, with planned expansion to Blackwell + DeckLink Quad 2.
