# Risks, Open Items, and Limitations

Updated 2026-12-24.

## Blocking open items

| # | Open item | Blocks | Action |
|---|---|---|---|
| P1 | **NVENC runs in an LXC container, not yet in the VM of the target design** | Sign-off of the target server layout | Decide between LXC and VM with VFIO; repeat `tests/e2e/run.py --encoder nvenc` there |
| P2 | **Ada Lovelace NVENC cannot encode interlaced H.264** (confirmed on the RTX 4070 Ti; the driver weaves the fields without any error) | 1080i output on RTX 4070 Ti | The engine refuses it. Choose: deinterlace to 1080p59.94 (works today) or Blackwell hardware (`docs/research/ada-vs-blackwell-decklink.md`) |
| P3 | **Published `v0.1.0` image contains GPL libraries** | Any redistribution of that image | Delete it from the registry (owner decision) and publish `v0.2.0` |
| P4 | **DeckLink Duo 2 passthrough & receiver 8ch/16ch SRT layout untested on hardware** | SDI ingest and production receiver sign-off | Pass `/dev/blackmagic/io0..3` to VM, verify SRT multi-PID layout with real receiver |

## Technical risks

| Risk | Likelihood | Impact | Status / Mitigation |
|---|---|---|---|
| **Ada Lovelace 1080i & 4:2:2 silicon gap** (no native field encode or 4:2:2 NVENC on RTX 4070 Ti) | **Certain** on Ada | **High** | Documented in `docs/research/ada-vs-blackwell-decklink.md`. Explicit `interlaced: preserve \| deinterlace` and `chroma` config fields; test Blackwell + GStreamer `nvcodec` SDK 13.0 support when available |
| **NVENC picture quality trails OBS** | Low | High | Measured as a tie with OBS-like settings on two clips (`bench/e4_picture_quality.sh`). Confirm with a real OBS capture |
| **Proxmox VFIO dual-passthrough (RTX 4070 Ti + DeckLink Duo 2)** IOMMU grouping or IRQ jitter | Medium | High | Validate clean IOMMU groups (`q35` + OVMF), PCIe link width, vCPU pinning, and 27 h soak (`tests/e2e/soak.py`) |
| **1080i one-field A/V shift** seen in 30 s PoC runs | — | — | **Closed:** the sync tool decoded audio and video on different time origins. The corrected tool measures under one field of error |
| **Backward audio timestamps on input switch** | — | — | **Closed by design:** the engine no longer uses `fallbackswitch`; timestamps are rewritten in one place ([ADR 0002](adr/0002-live-engine-architecture.md)) |
| **Ubuntu media packages pull GPL code into the engine** (`libavcodec` with `--enable-gpl`, `libgstx265.so`) | Certain | High | **Fixed & enforced in CI:** allowlist, LGPL FFmpeg build, and `docker/zero-gpl-gate.sh` |
| **Docker `systemd` cgroup driver revokes GPU devices** on `systemctl daemon-reload` (`nvidia-container-toolkit#48`) | High on default Ubuntu | High | Enforce Docker `cgroupfs` in `bench/host_preflight.sh` and `docker/compose.example.yml` |
| **Destination failure disrupts the program** | Low | High | **Mitigated & tested:** one pipeline per destination behind a GOP-aware gate; killed and frozen servers in `tests/e2e` |
| **Audio drift between sender and engine clocks** | High in long events | Medium | **Mitigated & tested:** the audio servo resamples to follow the timestamps, and the picture slips one frame when needed. Soak with senders ±100 ppm off |
| **Proprietary SDK licenses (NVIDIA, DeckLink, NDI)** prohibit bundling | Certain | Low | **Enforced:** bind-mount `:ro` from host / NVIDIA Container Toolkit; never bundled in `Dockerfile.engine` |

## Known limitations (by design or current milestone)

- RTMP outputs carry one stereo AAC mix per destination (protocol convention); multichannel audio (8ch/16ch) uses SRT/MPEG-TS.
- Current milestone deprioritizes HDR, 4K, ST 2110, custom Web UI, and panel preview while preserving their architectural contracts.
- No visual quality parity with OBS is claimed before a comparison with a real OBS capture.
