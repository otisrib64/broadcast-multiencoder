# Research: `libobs` as a Media Engine

Version analyzed: **OBS Studio 33.0.1** (tag published 2026-10-29), via GitHub `obsproject/obs-studio`.

Legend: **[P]** proven in code or test · **[E]** expected, to be confirmed · **[O]** open

## 1. Audio limits

| Fact | Source | Status |
|---|---|---|
| `#define MAX_AUDIO_MIXES 6` | `libobs/media-io/audio-io.h:28` | [P] |
| `#define MAX_AUDIO_CHANNELS 8` | `libobs/media-io/audio-io.h:29` | [P] |
| `TOTAL_AUDIO_SIZE = MAX_AUDIO_MIXES * MAX_AUDIO_CHANNELS * AUDIO_OUTPUT_FRAMES * sizeof(float)` | `audio-io.h:33` | [P] |
| Layouts `SPEAKERS_MONO … SPEAKERS_7POINT1` (FL, FR, FC, LFE, RL, RR, SL, SR) | `audio-io.h:67-74` | [P] |
| `MAX_CHANNELS 64` refers to output **video/scene channels**, not audio channels | `libobs/obs-defs.h:21` | [P] |

Consequences:
- **16 discrete channels do not fit** in a `libobs` mix (hard cap of 8), and those 8 carry surround-speaker semantics. Output speaker layout is global per instance (`obs_audio_info.speakers`), and sources are resampled and remixed into it (`libobs`'s resampler uses `swresample` with positional channel layouts). "Discrete" channels would be pushed through a surround remix matrix. [P for the cap; E for remix details—verify `audio-resampler-ffmpeg.c` if `libobs` is ever reconsidered]
- Six mixes per instance cap each program at **6 destinations with distinct mixes**.
- Source-to-mix routing is a per-source bitmask (`obs_source_set_audio_mixers`), not a channel-to-channel matrix with per-cell gain. The required matrix (`R-AU-3`/`R-AU-4`) does not exist in `libobs` core.

## 2. Inputs and outputs

| Module | Constraint | Status |
|---|---|---|
| `plugins/decklink` | Channel formats: none, 2.0, 2.1, 4.0, 4.1, 5.1, 7.1 (`const.h:30-37`). Maximum 8 channels, mapped to surround layouts. | [P] |
| `obs-ffmpeg` (media source) | Reads SRT/TS via `libavformat`; audio is converted to the global speaker layout. | [E] |
| `obs-outputs` (RTMP) | Single audio track per RTMP output (classic FLV). | [E] |
| `obs-ffmpeg-mux` / FFmpeg output | Supports multiple tracks (up to 6 mixes) in MPEG-TS/SRT. | [E] |

## 3. Graphics context (headless Linux)

- `libobs/obs-nix-platform.h:27-29` defines only `OBS_NIX_PLATFORM_X11_EGL` and `OBS_NIX_PLATFORM_WAYLAND`. [P]
- `libobs` renders all compositing on the GPU (`libobs-opengl`). Without a physical display, **Xvfb** (or a headless Wayland compositor) with EGL bound to the NVIDIA GPU is required. [E: untested; risk of EGL falling back to Mesa/`llvmpipe` inside containers if `NVIDIA_DRIVER_CAPABILITIES=graphics` is missing]
- `plugins/obs-nvenc` contains `nvenc-cuda.c` and `nvenc-opengl.c`: native Linux NVENC with a GL texture path. [P: exists; E: containerized behavior]

## 4. Sharing encoded video

`libobs` allows **one video `obs_encoder_t` to feed multiple outputs** (the same mechanism used for simultaneous streaming and recording). Each output gets its own audio encoder bound to one of the 6 mixes. [E: known behavior of `obs_output_set_video_encoder`; not directly tested here]

## 5. Library usage

- A custom application can selectively load only the modules it needs (`obs_load_all_modules2` with a filter, or `obs_open_module` per module). [E]
- Plugins compiled for OBS depend on the `libobs` ABI plus `obs-frontend-api`. Plugins requiring `obs-frontend-api` (UI) **cannot** run in a headless application without the Qt frontend. [E]
- **GPL-2.0-or-later** license: any application linking `libobs` is a derivative work and must be distributed under the GPL. [P: `COPYING`]

## 6. Comparison of the three `libobs` paths

| Path | What changes | Cost | Risk |
|---|---|---|---|
| Fork `libobs` for 16 discrete channels | `audio-io`, buffers, layouts, resampler, mixes, every audio encoder/output, DeckLink plugin | High and **recurring** (rebase on every release; upstream unlikely to accept since it contradicts the speaker-layout model) | High: subtle sync/remix regressions |
| `libobs` for video + custom audio engine | Capture audio outside `libobs`; custom muxing; explicit sync across two clocks | High: two media stacks | High: A/V drift, and SDI capture (video + audio on one card) would have to be split |
| Unmodified `libobs` | Nothing | Low | **Fails** `R-AU-1` (16 discrete channels) and `R-AU-8` beyond 6 destinations |

**Conclusion:** `libobs` cannot satisfy the core requirement without a deep, high-maintenance fork. It remains valuable as a **quality reference**: a stock OBS 33 instance running NVENC with identical parameters, compared via VMAF against the chosen engine (Stage 3N).
