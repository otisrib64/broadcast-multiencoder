# ADR 0001: Media Engine

- **Status:** Proposed (2026-10-29). Moves to *accepted* once Stages 3–5 (CPU) pass; reviewed after Stage 3N (NVENC + OBS comparison). *(See Addendum 2 below: accepted on 2026-12-22.)*
- **Decision makers:** Otis (project owner), Claude (proposal)

## Context

Core requirement: ≥16 **discrete** audio channels per program, a per-destination mix matrix (stereo pairs, mono→L/R duplication, weighted sums with per-cell gain/mute), SRT carrying all 16 channels, and RTMP carrying one stereo mix per destination. Additional requirements: hard-cut video contingency, one container per program, shared NVENC across containers, continuous headless operation, and encoding quality comparable to OBS.

## Options

| Criterion | A. Modified `libobs` | B. `libobs` (video) + custom audio | **C. GStreamer** | D. FFmpeg (CLI/libav) |
|---|---|---|---|---|
| 16 discrete channels | Core fork (6 mixes × 8 surround channels) | Yes, outside `libobs` | **Native** (`channel-mask=0`; DeckLink 16ch) | Yes (`libav`), no runtime matrix |
| Runtime per-destination matrix | Does not exist; must be built | Custom | **`audiomixmatrix`**, mutable properties | `pan`/`amerge`: fixed per process |
| Shared encode across destinations | Yes (one encoder, multiple outputs) | Yes | **`tee` after encoder** | `tee` muxer; one failing output disrupts the process |
| Slow-destination isolation | Partial | Partial | **Leaky `queue` + per-destination bin/pipeline** | Weak |
| Hard-cut contingency | Scene/transition | Scene | **`fallbackswitch`** (`gst-plugins-rs`) | Not native |
| Headless in container | Xvfb/EGL required | Xvfb/EGL | **No graphics context** (CUDA) | No graphics context |
| NVENC | `obs-nvenc` | `obs-nvenc` | `nvcodec` (`nvh264enc`…) | `h264_nvenc` |
| A/V sync | Single clock | **Two clocks** to keep in sync | Single pipeline clock | Single process |
| License | GPL | GPL | LGPL | LGPL/GPL |
| Maintenance cost | **High and recurring** | High | Medium | Medium (runtime switching is the weak spot) |

## Decision (proposal)

**Option C: GStreamer**, one process per program, structured as:
- Input → `fallbackswitch` (contingency) → one video encoder per profile → `tee` → destinations.
- 16 discrete audio channels → one `audiomixmatrix` per destination → per-destination audio encoder → destination muxer.
- Each destination isolated in its own bin/pipeline with a bounded `queue` and exponential-backoff reconnection, never taking down the main pipeline.

`libobs` remains the **quality reference**: a reference OBS 33 instance running NVENC with matching parameters for VMAF/PSNR comparison.

## Consequences

- (+) Satisfies the core requirement without forking upstream; contingency and destination isolation use mature components.
- (−) No OBS-style "scenes." Future overlays require `compositor`/`glvideomixer` or CUDA compositing.
- (−) The team must master GStreamer internals (dynamic pads, clocks, pipeline latency, `queue` safety nets).
- (?) NVENC quality parity with OBS: **must be proven** (Stage 3N).
- (?) NVENC field encoding for 1080i: depends on the target GPU generation.

## Languages

- Proofs of concept: `gst-launch-1.0`, bash, and Python (`numpy`) for signal analysis.
- Production engine: **Rust + `gstreamer-rs`** as the primary candidate (official, actively maintained bindings—the same ecosystem as the fallback plugins; strong typing; long-running process without GC). Alternative: Python + PyGObject if proofs show it suffices. To be decided at the end of Stage 5.
- Control service: TypeScript (Node.js) as the initial candidate, communicating with the Docker API and each engine via a local API (HTTP + events).

## Addendum (2026-10-29): Reduced Phase 1 scope

Phase 1 was scoped down to stereo audio with a single common mix and without the "Be Right Back" slate. Without the 16-channel requirement, FFmpeg or `libobs` could re-enter contention. **GStreamer was retained** because:
- 16 discrete channels with per-destination mixing remain a Phase 2 target, and switching media engines later would be far more expensive;
- Phase 1's primary risk is **destination isolation and recovery**, which GStreamer handles much more cleanly than FFmpeg's `tee` muxer (per-destination isolation, leaky queues, restarting only the affected branch);
- everything already validated in Stages 3–4 remains directly reusable.

## Addendum 2 (2026-12-22): Post-audit decisions (Step 0)

Following the deep source-code audit campaign across 12 repositories (355 documents) and CPU validation of Stages 3–6, the remaining open decisions in this ADR are closed:

- **Status:** **Accepted** for the modular per-program architecture (Steps 0 → 6), keeping hardware gates **E1–E3** as prerequisites for `v1.0.0`.
- **Production engine:** **Rust + `gstreamer-rs`** (GStreamer ≥ 1.28.5 on Ubuntu 26.04 LTS, pure headless CUDA with no X11/EGL). Eliminates GC pauses in 24/7 operation, avoids `gst-python`'s `NotWritableMiniObject` limitation in pad probes, and enables a native `StromBranchGuard` implementation with zero overhead.
- **Control service:** **Rust (`axum`)** in the same workspace as the engine (sharing configuration types, state models, and fail-closed secret redaction).
- **QA / CI suite:** remains in **Python (`pytest`, `numpy`) + `TSDuck`** inside the dedicated `docker/Dockerfile.qa` image.
- **Official license:** **`GPL-2.0-or-later`** since 2026-12-23 ([LICENSE](../../LICENSE)), so that improvements to distributed versions stay open; before that, dual `Apache-2.0 OR MIT`. See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md).
- **Image separation (Zero-GPL in production):** `docker/Dockerfile.engine` prohibits `gstreamer1.0-plugins-ugly`, `libx264`, `fdk-aac`, and `libobs` (enforced in CI); `docker/Dockerfile.qa` houses CPU test tools, `TSDuck`, and `FFmpeg`.
- **IP edge & HA:** 1 container per program + optional `MediaMTX` sidecar (MIT) + `keepalived` VRRP; for SPOF-free SDI HA, use a physical SDI distribution amplifier (avoiding `unixfdsink` in production until the `memfd:gst-shm` leak is patched and verified).

## Addendum 3 (2026-12-23): Operational Baseline & Ada/Blackwell Hardware Strategy

- **Initial operational baseline (not an architectural ceiling):** 4 simultaneous independent encoders (1 Docker container per program), 8 discrete audio channels per program (bus scales to 64), 1080i and 1080p without mandatory conversions, independent configurable A/V delays (`DelayConfig`/`DelayPlan`), strict CBR separating elementary video bitrate (`video_profiles[].bitrate_kbps`) from MPEG-TS transport muxrate (`destinations[].transport_bitrate_kbps`), OBS-benchmarked CBR image quality, SRT + RTMP outputs with automatic reconnection and fault isolation.
- **Reference hardware target:** Ubuntu Server 26.04 LTS inside a Proxmox Linux VM with PCIe VFIO GPU passthrough (**RTX 4070 Ti 12 GB — Ada Lovelace**) and **Blackmagic DeckLink Duo 2** (expansion path: **Blackwell** GPU + **DeckLink Quad 2**).
- **Ada Lovelace 1080i / 4:2:2 silicon constraint (critical):** Ada Lovelace NVENC lacks native hardware field-based interlaced encoding (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0`) and native 4:2:2 encoding, whereas NVIDIA Video Codec SDK 13.0 lists both for Blackwell (unverified in GStreamer `nvcodec` until hardware testing). See [docs/research/ada-vs-blackwell-decklink.md](../research/ada-vs-blackwell-decklink.md). No silent conversions are permitted: `interlaced` (`preserve | deinterlace`) and `chroma` (`yuv420 | yuv422 | yuv444`) remain explicit config fields.
- **Deprioritized (architecturally preserved):** HDR (`BT.2100 HLG/PQ`), 4K UHD, and ST 2110 are not prioritized for the initial milestone, but their schema/contract hooks remain intact in `bme-core`.
- **Stage 7 audio keep-alive finding:** `fallbackswitch` re-emits `SEGMENT` events on pad transitions, causing `avenc_aac` to drain and emit `-21.3 ms` backward priming timestamps. Placing `audiomixer` (`GstAudioAggregator`, LGPL) downstream of `fallbackswitch` is now an accepted pipeline invariant (proven on CI with 0 backward PTS jumps across 5 s and 15 s outages).
