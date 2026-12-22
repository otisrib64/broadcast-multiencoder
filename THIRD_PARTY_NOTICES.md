# Third-Party Notices & License Boundaries

This project is dual-licensed under **`Apache-2.0 OR MIT`** ([LICENSE-APACHE](LICENSE-APACHE) / [LICENSE-MIT](LICENSE-MIT)).

## Third-Party Components and Referenced Patterns

| Component | License | Usage | Compliance Notes |
| :--- | :--- | :--- | :--- |
| **GStreamer** (`core`, `base`, `good`, `bad`, `libav`) | LGPL-2.1+ | Dynamically linked (`.so`) at runtime | Kept dynamically replaceable in the production image (`docker/Dockerfile.engine`). |
| **`gst-plugins-rs`** (`fallbackswitch`, `livesync`, `gopbuffer`, `net/rtp`) | MPL-2.0 / MIT / Apache-2.0 (per plugin) | External plugins compiled via allowlist and pinned by tag/commit | File-level copyleft (MPL-2.0 with Exhibit B). Do not combine MPL-2.0 files with GPL code. |
| **`libsrt`** | MPL-2.0 | Dynamic library loaded via `gst-plugins-bad` | File-level copyleft, unmodified upstream library. |
| **`Eyevinn/strom`** | MIT OR Apache-2.0 | Architectural pattern reference (`srt_uri_check`, `wait-for-connection`, `StromBranchGuard`, `liveaudiorouter`) | Copyright (c) Eyevinn Technology AB. |
| **`bluenviron/mediamtx`** | MIT | Optional sidecar in a separate container | Copyright (c) 2019 aler9. |
| **`TSDuck`** | BSD-2-Clause | External tool used only in `docker/Dockerfile.qa` / CI | Excluded from the production image. |
| **`nv-codec-headers`** | MIT | Headers for runtime NVENC/NVDEC access | Proprietary driver is provided by the host. |

## Mandatory Image Boundaries (Zero-GPL / No Bundled Proprietary SDKs)

1. **Production image (`docker/Dockerfile.engine`):**
   - **Must not** include `gstreamer1.0-plugins-ugly`, `libx264`, `libx265`, `fdk-aac`, `libobs`, or FFmpeg builds compiled with `--enable-gpl` / `--enable-nonfree`.
   - Automated build and CI gates fail immediately if any prohibited package is detected.
2. **QA / Workbench image (`docker/Dockerfile.qa`):**
   - For testing, CI, and CPU validation only (contains `ffmpeg`, `x264enc`, `pytest`, `TSDuck`). **Do not redistribute as a production image.**
3. **Proprietary SDKs (Blackmagic DeckLink, NVIDIA Driver/CUDA Runtime, NDI SDK):**
   - **Never** commit to this repository or bake into published Docker images.
   - Must be installed on the Linux host by the operator and exposed at runtime via the NVIDIA Container Toolkit or explicit `:ro` bind mounts.
