# Research: NVENC, GPU, and Docker

Legend: **[P]** proven · **[E]** expected · **[O]** open

**Nothing in this document has been tested on hardware yet.** No Linux host with an NVIDIA GPU is available yet.

## GPU access inside containers

- With the **NVIDIA Container Toolkit** on the host, use `deploy.resources.reservations.devices` (Compose) or `--gpus device=0`. `privileged` mode is not required. [E]
- For NVENC, the container needs `NVIDIA_DRIVER_CAPABILITIES` to include **`video`** (mounts `libnvidia-encode.so`/`libnvcuvid.so`) and `compute` (CUDA). `graphics` is only needed when using EGL/GL—required by `libobs`, not by the GStreamer/CUDA path. [E]
- The driver comes from the **host**: container images must not bundle driver libraries. Image versions remain independent of host driver versions as long as the host driver supports the required Video Codec SDK version. [E]
- GStreamer's `nvcodec` loads CUDA and NVENC dynamically at runtime. Images compile without the CUDA SDK, and elements (`nvh264enc`, `nvh265enc`, `nvcudah264enc`) register automatically whenever a GPU is present. [E]

## Concurrent NVENC sessions

- **GeForce** (unqualified) cards: capped at **8 concurrent sessions per system across all unqualified cards**, per the NVENC Application Note for Video Codec SDK 13.0. [E: [NVIDIA](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-application-note/index.html)]
- This limit has risen over time (2/3 → 5 → 8). Community reports indicate the 8-session cap requires Linux driver ≥ 550.54.14. [E: [NVIDIA forums](https://forums.developer.nvidia.com/t/how-to-increase-number-of-nvenc-concurrent-sessions/169367), [Tom's Hardware](https://tomshardware.com/news/nvidia-increases-concurrent-nvenc-sessions-on-consumer-gpus)]
- **Workstation / datacenter** GPUs (RTX Ax000, L4, L40…): no artificial cap; ceiling is physical silicon throughput (number of NVENC engines × throughput). [E]
- Unofficial driver patches that bypass the session limit **will not be used** (unsupported and break across driver updates).
- Design impact: each **video profile** consumes one session per program. Sharing the encode across destinations (via `tee`/fan-out) keeps session count low: 4 programs × 1 profile = 4 sessions.

## Capacity

No density numbers exist yet. Stage 3N will benchmark, per GPU: concurrent sessions × resolution × FPS × preset (`p1`–`p7`) × tune × multipass × lookahead, measuring encoder utilization (`nvidia-smi dmon -s u`), VRAM usage, and encode latency. **No per-GPU capacity will be promised beforehand.**

Docker does not multiply hardware: all containers share the host's GPU, driver, NVENC engines, VRAM, CPU, system RAM, and network interface.

## Capture devices

- DeckLink: `devices: ["/dev/blackmagic:/dev/blackmagic"]` plus bind-mounting the host's `libDeckLinkAPI.so` libraries. No `privileged` mode needed. [E]
- NDI/OMT: network-based; mDNS discovery requires `network_mode: host` or a discovery server.

## Visual quality comparable to OBS

OBS uses the exact same NVENC hardware. Output quality depends on encoder configuration: preset (`p1`–`p7`), tuning (HQ/LL/ULL), multipass (quarter/full), lookahead, spatial/temporal AQ, B-frames, GOP length, and rate control (CBR/VBR/CQP). The plan is to **replicate** the reference OBS parameters in `nvh264enc` and measure VMAF/PSNR on the identical source. [O]
