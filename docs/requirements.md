# Consolidated Requirements

## Glossary

| Term | Definition |
|---|---|
| **Video program** (program) | A video signal and its associated audio channels coming from one input. Unit of isolation: one process/container per program. |
| **Audio channel** | A discrete mono signal identified by input position (`1..N`) and name, with no speaker/surround semantics. |
| **Track** | An elementary audio stream inside an output container (e.g., an audio PID in MPEG-TS). A track may contain 1, 2, or N channels. |
| **Mix** | A matrix generating output channels (e.g., L/R) from input channels, with per-contribution gain and mute. |
| **Video profile** | The combination of codec, resolution, FPS, bitrate, preset, and GOP. Destinations sharing a profile share a single video encode. |
| **Destination** | An output target (protocol + endpoint + credentials) bound to a video profile and one or more audio mixes/tracks. |
| **Encoding session** | A running video or audio encoder instance. NVENC sessions are a finite GPU resource. |

## Phased scope (decision of 2026-10-29)

The project is delivered in two phases. Phase 2 requirements remain **architectural targets**: the architecture must not preclude them, even though they are not implemented in Phase 1.

| Phase 1 (current) | Phase 2 (targets) |
|---|---|
| **Stereo** audio: one pair selected from input, **one common mix** shared across all destinations of the program | ≥16 discrete channels and **per-destination mixing** (`R-AU-1…8`) |
| **Keep-alive**: if input drops, output keeps running at the same cadence (last frame or black + silence) so destinations stay connected | **"Be Right Back" slate**: configurable image, manual/auto switching, hysteresis (`R-CT-1…6`) |
| SRT input | SDI DeckLink, NDI, OMT |
| Isolated RTMP/SRT destinations, bounded queues, backoff reconnection | Panel preview / monitoring |
| One container per program; central control service; API (Companion); minimal UI | |
| NVENC once a GPU host is available (`x264` until then) | |

In Phase 1, requirements `R-AU-1…8` and `R-CT-1…6` below serve as design targets. Phase 1 strictly requires keep-alive, common stereo audio, and A/V sync (`R-AU-6`).

## Functional requirements

### Inputs
- `R-IN-1`: Extensible input architecture: SRT (current priority), SDI DeckLink (next priority), NDI, and OMT.
- `R-IN-2`: Initial validation stage uses a synthetic source + SRT.
- `R-IN-3`: Support 1080i59.94 and 1080p59.94 while preserving cadence, field order, timestamps, and colorimetry. Every conversion must be explicit and configurable.

### Audio (core requirement)
- `R-AU-1`: ≥16 discrete input channels per program, with no automatic downmix, summing, or surround conversion.
- `R-AU-2`: Preserve channel identity and order; allow naming, selecting, and reordering.
- `R-AU-3`: Build stereo pairs; duplicate mono to L and R; sum channels configurably.
- `R-AU-4`: Per-contribution (matrix cell) gain and mute; map arbitrary inputs to L/R of each mix.
- `R-AU-5`: Persist and restore channel maps and mixes (versioned configuration).
- `R-AU-6`: Maintain tight A/V synchronization with video.
- `R-AU-7`: Explicit gain and clipping rules; **no** compressor, loudness normalization, or limiter unless explicitly configured.
- `R-AU-8`: Each destination has its own independent mix.

### Encoding and destinations
- `R-EN-1`: Codec, resolution, FPS, bitrate, rate control, preset, GOP, etc. configurable per profile.
- `R-EN-2`: Destinations sharing the same profile share a single video encode; audio is encoded per destination.
- `R-DS-1`: Each destination has its own protocol, endpoint, credentials, bound profile and mix, state, statistics, and logs.
- `R-DS-2`: Per-destination start, stop, and reconnect commands; recovery with progressive backoff.
- `R-DS-3`: Failure or slowness of one destination must never block others (bounded queues, explicit drop policy).
- `R-DS-4`: SRT carries 16 channels laid out according to the format agreed with the receiver; RTMP starts with one stereo mix per destination.

### Contingency
- `R-CT-1`: Confirmed input loss → hard cut to a configurable slate image while preserving output format and timing.
- `R-CT-2`: Detection combines input status **and** frame arrival; black video or silence alone does not prove signal loss.
- `R-CT-3`: Configurable failure-confirmation and recovery-confirmation timers (hysteresis).
- `R-CT-4`: Both manual and automatic triggering; automatic or manual return.
- `R-CT-5`: Silence during contingency (optional alternate audio).
- `R-CT-6`: Input contingency operates independently of output destination failures.

### Operations
- `R-OP-1`: Central control service manages all instances; API for Bitfocus Companion; Web UI per program/destination.
- `R-OP-2`: Closing the browser affects nothing; multiple browsers view the same live state.
- `R-OP-3`: Persistent configuration, automatic restart on crash, log rotation, and stream-key protection.
- `R-OP-4`: One container per program with isolated config/state/logs; shared GPU with explicit device access; no `privileged` containers by default.

## Out of initial scope
Browser Source / Chromium, text overlays, artistic transitions, slides/playlists/media players, virtual camera, screen/window/game capture, platform chat/login, replay buffer, scene editor / studio mode, Lua/Python scripting. Panel preview/monitoring is deferred to a future stage.

## Non-functional requirements
- Encoding quality comparable to an equivalent OBS configuration, **measured** (VMAF/PSNR) rather than assumed.
- Continuous 24/7 operation (target: 24-hour soak test with zero frame drops and zero memory leaks).
- No per-GPU channel density claims before running real hardware benchmarks.

## Explicit hypotheses
- `H1`: Downstream SRT receivers accept MPEG-TS carrying multiple stereo AAC audio PIDs. A single 16-channel PID (SMPTE 302M PCM or multichannel AAC) depends on the specific receiver.
- `H2`: Audio sample rate is 48 kHz end to end.
- `H3`: Final program count and target GPU hardware are still to be decided.
