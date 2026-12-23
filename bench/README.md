# Qualification Bench (Experiments E1–E4)

Reproducible scripts to validate real target hardware before promoting the production engine (`v1.0.0`).
**None of these GPU/SDI experiments have been executed on real hardware yet** — every claim remains `[O]` open until run on the target Proxmox Linux VM.

## Reference Hardware Target

| Component | Initial Lab Target | Expansion / Future Target |
|---|---|---|
| OS | Ubuntu Server 26.04 LTS | — |
| Virtualization | Linux VM on Proxmox with PCIe VFIO GPU passthrough | Bare-metal or Proxmox HA cluster |
| GPU | NVIDIA RTX 4070 Ti 12 GB (Ada Lovelace, dual 8th-gen NVENC) | NVIDIA Blackwell (9th-gen NVENC: native 4:2:2 + H.264 interlaced) |
| SDI Capture | Blackmagic DeckLink Duo 2 (4× 3G-SDI) | Blackmagic DeckLink Quad 2 (8× 3G-SDI) |
| Initial Workload | 4 simultaneous independent programs, 8 discrete audio channels/program, 1080i/1080p, CBR | 8+ programs, 16–64 discrete channels, HDR/4K/ST 2110 |

## 1. Linux Host Prerequisites

Before running E1–E4, run the read-only preflight audit inside the Ubuntu Server 26.04 VM:

```bash
./bench/host_preflight.sh
```

Required host setup:
1. **Docker on `cgroupfs`** (prevents `NVIDIA/nvidia-container-toolkit#48`, where `systemctl daemon-reload` revokes `/dev/nvidia*` from running containers):
   - `/etc/docker/daemon.json`: `{"exec-opts": ["native.cgroupdriver=cgroupfs"]}`
   - udev rule: `nvidia-ctk system create-dev-char-symlinks --create-all`
2. **UDP socket buffers (SRT):**
   ```bash
   sudo sysctl -w net.core.rmem_max=104857600 net.core.wmem_max=104857600
   ```
3. **DeckLink Duo 2 / Quad 2 without `--privileged`:** bind-mount only `/dev/blackmagic/ioN` and `/usr/lib/libDeckLinkAPI.so:ro` per program container.

## 2. The 4 Experiments and PASS / FAIL Criteria

| Exp. | Script | Objective | Pass Criteria (PASS) |
| :--- | :--- | :--- | :--- |
| **E1** | `bench/e1_nvenc_sessions.sh` | Concurrent CBR NVENC sessions (`4×` baseline, `8×` headroom), `% enc` + VRAM MB (`dmon`), plus `--probe-interlaced` check for Ada vs. Blackwell | 100% stable sessions, peak `% enc < 80%`, zero `NV_ENC_ERR_*` / OOM; empirical interlaced probe logged |
| **E2** | `bench/e2_hdr_color_vui.sh` | Pure headless CUDA path (no EGL/`llvmpipe`) and exact VUI colorimetry (`BT.709 tv` SDR; optional future `BT.2100 HLG/PQ`) | `ffprobe` confirms exact `primaries`/`transfer`/`matrix`, `BME_REQUIRE_GPU=1` green |
| **E3** | `bench/e3_soak_failover.sh` | DeckLink Duo 2 without `--privileged`, fault isolation, and 24–27 h soak (33-bit PTS rollover) | Zero monotonic FD/RSS growth, `UdpRcvbufErrors == 0`, zero freeze at 26.5 h rollover |
| **E4** | `bench/e4_obs_vmaf_compare.sh` | CBR visual quality parity vs. OBS reference capture (PSNR/SSIM/VMAF) + distinct video vs. MPEG-TS transport muxrate | Quality within target delta of OBS on identical source; transport CBR matches configured muxrate |

## 3. Usage Examples

```bash
# 1) Build both images
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .

# 2) E1 — 4x RTX 4070 Ti baseline (then test 8x headroom) + interlace capability probe
./bench/e1_nvenc_sessions.sh --image broadcast-multiencoder:engine --sessions 4 --codec h264 --bitrate-kbps 6000 --seconds 60
./bench/e1_nvenc_sessions.sh --image broadcast-multiencoder:engine --probe-interlaced

# 3) E2 — Pure CUDA + BT.709/BT.2100 VUI check
./bench/e2_hdr_color_vui.sh --image broadcast-multiencoder:engine --qa-image broadcast-multiencoder:qa

# 4) E3 — DeckLink Duo 2 non-privileged probe + soak (300 s smoke or 97200 s = 27 h full)
./bench/e3_soak_failover.sh --image broadcast-multiencoder:qa --decklink-device /dev/blackmagic/io0 --seconds 300

# 5) E4 — CBR visual quality comparison vs. OBS reference capture
./bench/e4_obs_vmaf_compare.sh --source /path/to/reference.mkv --obs-ref /path/to/obs_cbr_6m.ts --video-bitrate-kbps 6000 --transport-bitrate-kbps 8000
```
