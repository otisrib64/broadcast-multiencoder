# Third-Party Notices & License Boundaries

The project's own code is licensed under **`GPL-2.0-or-later`** ([LICENSE](LICENSE), [COPYRIGHT](COPYRIGHT)). Third-party components keep their original licenses. Historical project notices are preserved in [docs/licensing/legacy](docs/licensing/legacy/README.md) without offering a permissive alternative for new code.

## Third-Party Components and Referenced Patterns

| Component | License | Usage | Compliance Notes |
| :--- | :--- | :--- | :--- |
| **GStreamer** (`core`, `base`, `good`, `bad`, `libav`) | LGPL-2.1+ | Dynamically linked (`.so`) at runtime; allowlisted plugins only | Kept dynamically replaceable in the production image (`docker/Dockerfile.engine`). |
| **FFmpeg** (`libavcodec`, `libavutil`, `libavformat`, `libavfilter`) | LGPL-2.1+ | Built from Ubuntu's source package with `--disable-gpl --disable-nonfree --disable-version3` | Decoders AAC/H.264/HEVC and the AAC encoder only. Source: `apt-get source ffmpeg` on Ubuntu 26.04; flags in `docker/Dockerfile.engine`. |
| **OpenH264** | BSD-2-Clause | CPU encoder in the production image | Distribution build: Cisco's binary patent license does not apply. Check H.264 patent terms before distributing. |
| **`gst-plugins-rs`** (`fallbackswitch`) | MPL-2.0 | Used only by the PoCs in `docker/Dockerfile.qa` | Not in the production image. |
| **`libsrt`** | MPL-2.0 | Dynamic library loaded via `gst-plugins-bad` | File-level copyleft, unmodified upstream library. |
| **`Eyevinn/strom`** | MIT OR Apache-2.0 | Architectural pattern reference (`srt_uri_check`, `wait-for-connection`, `StromBranchGuard`, `liveaudiorouter`) | Copyright (c) Eyevinn Technology AB. |
| **`bluenviron/mediamtx`** | MIT | Optional sidecar in a separate container | Copyright (c) 2019 aler9. |
| **`TSDuck`** | BSD-2-Clause | External tool used only in `docker/Dockerfile.qa` / CI | Excluded from the production image. |
| **`nv-codec-headers`** | MIT | Headers for runtime NVENC/NVDEC access | Proprietary driver is provided by the host. |

## Mandatory Image Boundaries (reviewed media dependencies / no bundled proprietary SDKs)

1. **Production image (`docker/Dockerfile.engine`):**
   - **Must not** include `gstreamer1.0-plugins-ugly`, `libx264`, `libx265`, `fdk-aac`, `libobs`, or FFmpeg builds compiled with `--enable-gpl` / `--enable-nonfree`.
   - Files enter by allowlist: `docker/collect-runtime.sh` copies the listed plugins and their `ldd` closure, and fails if the source package of any file is missing from `docker/runtime-licenses.tsv`.
   - `docker/zero-gpl-gate.sh` runs in the build and in CI: it checks licenses, plugin and codec inventory, and the FFmpeg configuration actually compiled in. CI also proves that it rejects injected GPL codecs.
   - Scope: the media process and everything it loads. The base image's shell and core utilities are GPL programs merely aggregated in the image.
2. **QA / Workbench image (`docker/Dockerfile.qa`):**
   - For testing, CI, and CPU validation only (contains `ffmpeg`, `x264enc`, `pytest`, `TSDuck`). **Do not redistribute as a production image.**
3. **Proprietary SDKs (Blackmagic DeckLink, NVIDIA Driver/CUDA Runtime, NDI SDK):**
   - **Never** commit to this repository or bake into published Docker images.
   - Must be installed on the Linux host by the operator and exposed at runtime via the NVIDIA Container Toolkit or explicit `:ro` bind mounts.

## Redistribution checklist

- Provide recipients with the complete corresponding source for covered binaries and modifications, including relevant build/install scripts and dependencies where required, using a method permitted by the applicable GPL version. A private repository link alone is insufficient when recipients cannot access that source.
- Review the effective GPL version of each combined work: GPL-2.0-only cannot be combined with Apache-2.0; GPL-2.0-or-later permits choosing GPLv3 when required. Preserve applicable third-party notices and license files.
- Review proprietary SDK linking/driver exceptions and codec patent obligations separately before distribution. Host injection alone does not establish legal compatibility.
- Keep the current runtime allowlist and QA separation until any new GPL dependency is explicitly approved and tested. Do not redistribute the historical v0.1.0 image until its licensing and source-distribution obligations are resolved.
- See [ADR 0003](docs/adr/0003-project-licensing.md). No automated allowlist by itself proves complete legal compliance.
