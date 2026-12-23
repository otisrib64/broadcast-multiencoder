# Risks, Open Items, and Limitations

Updated 2026-12-23.

## Blocking open items

| # | Open item | Blocks | Action |
|---|---|---|---|
| P1 | **No physical execution on the Proxmox Linux VM (RTX 4070 Ti + Ubuntu 26.04) yet** | Hardware qualification (`E1–E4`), any NVENC throughput/VRAM/quality claim | Provision VM with VFIO GPU passthrough + Docker `cgroupfs`; execute `bench/host_preflight.sh` and `bench/e1..e4` |
| P2 | **Ada Lovelace NVENC lacks native hardware interlaced H.264 encoding** (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0`) | 1080i preservation on RTX 4070 Ti under Zero-GPL | Run `bench/e1_nvenc_sessions.sh --probe-interlaced`; decide explicit GPU deinterlace on Ada vs. Blackwell hardware validation (`docs/research/ada-vs-blackwell-decklink.md`) |
| P3 | **`bme-engine` does not yet instantiate a live GStreamer pipeline** (currently `validate`/`plan` CLI; `bme-control` runs in `Simulated` mode unless fed telemetry) | End-to-end production Rust engine (Stage 8) | Wire `gstreamer-rs` (or supervised pipeline worker) inside `crates/engine` and connect commands/telemetry with `bme-control` |
| P4 | **DeckLink Duo 2 passthrough & receiver 8ch/16ch SRT layout untested on hardware** | SDI ingest and production receiver sign-off | Pass `/dev/blackmagic/io0..3` to VM, run `bench/e3_soak_failover.sh --decklink-device`, verify SRT multi-PID layout with real receiver |

## Technical risks

| Risk | Likelihood | Impact | Status / Mitigation |
|---|---|---|---|
| **Ada Lovelace 1080i & 4:2:2 silicon gap** (no native field encode or 4:2:2 NVENC on RTX 4070 Ti) | **Certain** on Ada | **High** | Documented in `docs/research/ada-vs-blackwell-decklink.md`. Explicit `interlaced: preserve \| deinterlace` and `chroma` config fields; test Blackwell + GStreamer `nvcodec` SDK 13.0 support when available |
| **GStreamer NVENC CBR visual quality trails OBS** due to preset/tune/multipass/AQ/VBV mismatch | Medium | High | Replicate OBS NVENC parameters exactly and measure via `bench/e4_obs_vmaf_compare.sh` (PSNR/SSIM/VMAF) + verify video vs. MPEG-TS transport CBR muxrate |
| **Proxmox VFIO dual-passthrough (RTX 4070 Ti + DeckLink Duo 2)** IOMMU grouping or IRQ jitter | Medium | High | Validate clean IOMMU groups (`q35` + OVMF), PCIe link width, vCPU pinning, and 27 h soak (`bench/e3_soak_failover.sh`) |
| **1080i one-field (~16.7 ms) A/V phase shift** observed mid-way through 30 s PoC 03 runs | Medium | Medium | Root cause still open (hypothesis: live test sender `interlace` slips field phase); verify raw sender capture before assuming engine bug |
| **`fallbackswitch` pad switch triggers `-21.3 ms` backward audio PTS** in `avenc_aac` | High (without fix) | High | **Mitigated & proven in CI:** `audiomixer` (`latency=40ms`, LGPL) downstream of `fallbackswitch` yields `0` backward PTS jumps across 5 s and 15 s outages |
| **Ubuntu 26.04 `gstreamer1.0-plugins-bad` ships GPL `libgstx265.so`** | Certain | High | **Mitigated & enforced in CI:** stripped in `Dockerfile.engine` before Zero-GPL build gate |
| **Docker `systemd` cgroup driver revokes GPU devices** on `systemctl daemon-reload` (`nvidia-container-toolkit#48`) | High on default Ubuntu | High | Enforce Docker `cgroupfs` in `bench/host_preflight.sh` and `docker/compose.example.yml` |
| **Destination reconnection disrupts main pipeline** (`FLOW_ERROR` on `tee`) | Medium | High | **Mitigated in PoC 03 (Stage 6):** isolated per-destination pipeline (`appsink → appsrc`), bounded leaky queues, exponential backoff; must be preserved when porting to Rust |
| **Audio drift on SRT/SDI sources with differing clocks** | Medium | Medium | Measure during 24–27 h soak (`bench/e3_soak_failover.sh`); `audiomixer` + explicit clock skew handling in Rust engine |
| **Proprietary SDK licenses (NVIDIA, DeckLink, NDI)** prohibit bundling | Certain | Low | **Enforced:** bind-mount `:ro` from host / NVIDIA Container Toolkit; never bundled in `Dockerfile.engine` |

## Known limitations (by design or current milestone)

- RTMP outputs carry one stereo AAC mix per destination (protocol convention); multichannel audio (8ch/16ch) uses SRT/MPEG-TS.
- Current milestone deprioritizes HDR, 4K, ST 2110, custom Web UI, and panel preview while preserving their architectural contracts.
- No per-GPU channel density or OBS visual quality parity is claimed before running real hardware benchmarks (`bench/e1..e4`).
