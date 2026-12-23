# Risks, Open Items, and Limitations

Updated 2026-12-23.

## Blocking open items

| # | Open item | Blocks | Action |
|---|---|---|---|
| P1 | **No physical execution on the Proxmox Linux VM (RTX 4070 Ti + Ubuntu 26.04) yet** | Hardware qualification (`E1–E4`), any NVENC throughput/VRAM/quality claim | Provision VM with VFIO GPU passthrough + Docker `cgroupfs`; execute `bench/host_preflight.sh` and `bench/e1..e4` |
| P2 | **Ada Lovelace NVENC lacks native hardware interlaced H.264 encoding** (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0`) | 1080i preservation on RTX 4070 Ti under Zero-GPL | Run `bench/e1_nvenc_sessions.sh --probe-interlaced`; decide explicit GPU deinterlace on Ada vs. Blackwell hardware validation (`docs/research/ada-vs-blackwell-decklink.md`) |
| P3 | **Published `v0.1.0` image contains GPL libraries** | Any redistribution of that image | Delete it from the registry (owner decision) and publish `v0.2.0` |
| P4 | **DeckLink Duo 2 passthrough & receiver 8ch/16ch SRT layout untested on hardware** | SDI ingest and production receiver sign-off | Pass `/dev/blackmagic/io0..3` to VM, run `bench/e3_soak_failover.sh --decklink-device`, verify SRT multi-PID layout with real receiver |

## Technical risks

| Risk | Likelihood | Impact | Status / Mitigation |
|---|---|---|---|
| **Ada Lovelace 1080i & 4:2:2 silicon gap** (no native field encode or 4:2:2 NVENC on RTX 4070 Ti) | **Certain** on Ada | **High** | Documented in `docs/research/ada-vs-blackwell-decklink.md`. Explicit `interlaced: preserve \| deinterlace` and `chroma` config fields; test Blackwell + GStreamer `nvcodec` SDK 13.0 support when available |
| **GStreamer NVENC CBR visual quality trails OBS** due to preset/tune/multipass/AQ/VBV mismatch | Medium | High | Replicate OBS NVENC parameters exactly and measure via `bench/e4_obs_vmaf_compare.sh` (PSNR/SSIM/VMAF) + verify video vs. MPEG-TS transport CBR muxrate |
| **Proxmox VFIO dual-passthrough (RTX 4070 Ti + DeckLink Duo 2)** IOMMU grouping or IRQ jitter | Medium | High | Validate clean IOMMU groups (`q35` + OVMF), PCIe link width, vCPU pinning, and 27 h soak (`bench/e3_soak_failover.sh`) |
| **1080i one-field A/V shift** seen in 30 s PoC runs | — | — | **Closed:** the sync tool decoded audio and video on different time origins. The corrected tool measures under one field of error |
| **Backward audio timestamps on input switch** | — | — | **Closed by design:** the engine no longer uses `fallbackswitch`; timestamps are rewritten in one place ([ADR 0002](adr/0002-live-engine-architecture.md)) |
| **Ubuntu media packages pull GPL code into the engine** (`libavcodec` with `--enable-gpl`, `libgstx265.so`) | Certain | High | **Fixed & enforced in CI:** allowlist, LGPL FFmpeg build, and `docker/zero-gpl-gate.sh` |
| **Docker `systemd` cgroup driver revokes GPU devices** on `systemctl daemon-reload` (`nvidia-container-toolkit#48`) | High on default Ubuntu | High | Enforce Docker `cgroupfs` in `bench/host_preflight.sh` and `docker/compose.example.yml` |
| **Destination failure disrupts the program** | Low | High | **Mitigated & tested:** one pipeline per destination behind a GOP-aware gate; killed and frozen servers in `tests/e2e` |
| **Audio drift between sender and engine clocks** | High in long events | Medium | **Open:** video slips single frames cleanly, but `audiomixer` resyncs after about 40 ms of drift, which clicks (every 13 min at 50 ppm). Roadmap step 3 |
| **Proprietary SDK licenses (NVIDIA, DeckLink, NDI)** prohibit bundling | Certain | Low | **Enforced:** bind-mount `:ro` from host / NVIDIA Container Toolkit; never bundled in `Dockerfile.engine` |

## Known limitations (by design or current milestone)

- RTMP outputs carry one stereo AAC mix per destination (protocol convention); multichannel audio (8ch/16ch) uses SRT/MPEG-TS.
- Current milestone deprioritizes HDR, 4K, ST 2110, custom Web UI, and panel preview while preserving their architectural contracts.
- No per-GPU channel density or OBS visual quality parity is claimed before running real hardware benchmarks (`bench/e1..e4`).
