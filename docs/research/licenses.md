# Research: Licenses and Redistribution

This is not legal advice; it is an engineering matrix for deciding what may be bundled inside Docker images.

| Component | License | Allowed in image? | Notes |
|---|---|---|---|
| GStreamer core / base / good | LGPL-2.1+ | Yes | Dynamically linked |
| `gst-plugins-bad` (`srt`, `decklink`, `nvcodec`, `mpegtsmux`) | LGPL-2.1+ | Yes | |
| `gst-plugins-ugly` (`x264enc`) | GPL (via `libx264`) | QA only (pending compatibility and redistribution review) | Used only in CPU/test profile |
| `gst-plugins-rs` (`fallbackswitch`, `livesync`, `ndi`) | MPL-2.0 / LGPL / Apache (per plugin) | Yes | Check per plugin |
| `libsrt` | MPL-2.0 | Yes | |
| FFmpeg (test tools) | LGPL/GPL depending on build flags | Yes (without `--enable-nonfree`) | `fdk-aac` is nonfree: **do not redistribute** |
| `libobs` / OBS | GPL-2.0-or-later | Not in production | Quality reference only; future integration requires compatibility review |
| NVIDIA driver / `libnvidia-encode` | Proprietary | **No**: provided by host via Container Toolkit | |
| `nv-codec-headers` | MIT | Yes | |
| Blackmagic Desktop Video / DeckLink SDK | Proprietary EULA | **No** bundling in public images | Bind-mount from host |
| NDI SDK | Proprietary NDI license | **No** bundling without license review | Bind-mount from host |
| `libomt` (OMT) | MIT | Yes | Maturity still to be assessed |
| MediaMTX | MIT | Yes (separate container) | Optional |

AAC encoder: `avenc_aac` (native FFmpeg, LGPL) and `fdkaacenc` (FDK license, nonfree) are the options. Quality comparison is scheduled for Stage 5. The project now chooses `GPL-2.0-or-later`; see [ADR 0003](../adr/0003-project-licensing.md) and [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md). This does not automatically authorize every GPL dependency or proprietary SDK.
