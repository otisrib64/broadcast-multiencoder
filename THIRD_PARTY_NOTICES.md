# Third-Party Notices & License Boundaries

This project is licensed under **`GPL-2.0-or-later`** ([LICENSE](LICENSE)). Revisions before the license change were offered under `Apache-2.0 OR MIT`, and copies obtained then keep those terms.

**Binaries are effectively GPL-3.0-or-later.** The engine and the control service link `sync_wrapper`, which is Apache-2.0 only. That license is compatible with GPL version 3 but not with version 2, so the "or later" option is what allows distribution. Whoever distributes a binary or an image must also offer the corresponding source.

## Third-Party Components and Referenced Patterns

| Component | License | Usage | Compliance Notes |
| :--- | :--- | :--- | :--- |
| **GStreamer** (`core`, `base`, `good`, `bad`, `libav`) | LGPL-2.1+ | Dynamically linked (`.so`) at runtime; allowlisted plugins only | Kept dynamically replaceable in the production image (`docker/Dockerfile.engine`). |
| **FFmpeg** (`libavcodec`, `libavutil`, `libavformat`, `libavfilter`) | LGPL-2.1+ | Built from Ubuntu's source package with `--disable-gpl --disable-nonfree --disable-version3` | Decoders AAC/H.264/HEVC and the AAC encoder only. Source: `apt-get source ffmpeg` on Ubuntu 26.04; flags in `docker/Dockerfile.engine`. |
| **OpenH264** | BSD-2-Clause | CPU encoder in the production image | Distribution build: Cisco's binary patent license does not apply. Check H.264 patent terms before distributing. |
| **`libsrt`** | MPL-2.0 | Dynamic library loaded via `gst-plugins-bad` | File-level copyleft, unmodified upstream library. |
| **`Eyevinn/strom`** | MIT OR Apache-2.0 | Architectural pattern reference (`srt_uri_check`, `wait-for-connection`, `StromBranchGuard`, `liveaudiorouter`) | Copyright (c) Eyevinn Technology AB. |
| **`bluenviron/mediamtx`** | MIT | Optional sidecar in a separate container | Copyright (c) 2019 aler9. |
| **`TSDuck`** | BSD-2-Clause | External tool used only in `docker/Dockerfile.qa` / CI | Excluded from the production image. |
| **`nv-codec-headers`** | MIT | Headers for runtime NVENC/NVDEC access | Proprietary driver is provided by the host. |

## Pictures

The files in `docs/images/comparison` are not covered by the license of this project. `bunny-*` come from Big Buck Bunny, © 2008 Blender Foundation, CC BY 3.0. `fans-*` come from "World Cup", © James Leslie Skinner, CC BY-SA 4.0. [Details](docs/picture-comparison.md#credits)

## Mandatory Image Boundaries (No GPL Media Libraries / No Bundled Proprietary SDKs)

1. **Production image (`docker/Dockerfile.engine`):**
   - The project is GPL, but its media libraries stay LGPL or permissive ("Zero-GPL" in this repository refers to them).
   - **Must not** include `gstreamer1.0-plugins-ugly`, `libx264`, `libx265`, `fdk-aac`, `libobs`, or FFmpeg builds compiled with `--enable-gpl` / `--enable-nonfree`.
   - Files enter by allowlist: `docker/collect-runtime.sh` copies the listed plugins and their `ldd` closure, and fails if the source package of any file is missing from `docker/runtime-licenses.tsv`.
   - `docker/zero-gpl-gate.sh` runs in the build and in CI: it checks licenses, plugin and codec inventory, and the FFmpeg configuration actually compiled in. CI also proves that it rejects injected GPL codecs.
   - Scope: the media process and everything it loads. The base image's shell and core utilities are GPL programs merely aggregated in the image.
2. **QA / Workbench image (`docker/Dockerfile.qa`):**
   - For testing, CI, and CPU validation only (contains `ffmpeg`, `x264enc`, `pytest`, `TSDuck`). **Do not redistribute as a production image.**
3. **Proprietary SDKs (Blackmagic DeckLink, NVIDIA Driver/CUDA Runtime, NDI SDK):**
   - **Never** commit to this repository or bake into published Docker images.
   - Must be installed on the Linux host by the operator and exposed at runtime via the NVIDIA Container Toolkit or explicit `:ro` bind mounts.
