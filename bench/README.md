# Qualification Bench (Stage 0 — Experiments E1, E2, and E3)

Reproducible scripts to validate the target hardware (**Linux + NVIDIA Pro GPU + DeckLink SDI**) before promoting the production engine (`v1.0.0`).

## 1. Linux Host Prerequisites

Before running E1–E3, execute the read-only preflight audit:

```bash
./bench/host_preflight.sh
```

Recommended configuration on the production Linux host:
1. **Docker on `cgroupfs`** (prevents `NVIDIA/nvidia-container-toolkit#48`, where `systemctl daemon-reload` revokes `/dev/nvidia*` from running containers):
   - `/etc/docker/daemon.json`: `{"exec-opts": ["native.cgroupdriver=cgroupfs"]}`
   - udev rule: `nvidia-ctk system create-dev-char-symlinks --create-all`
2. **UDP socket buffers (SRT/ST 2110):**
   ```bash
   sudo sysctl -w net.core.rmem_max=104857600 net.core.wmem_max=104857600
   ```
3. **DeckLink without `--privileged`:** mount only `/dev/blackmagic/ioN` and `/usr/lib/libDeckLinkAPI.so:ro` (see `e3_soak_failover.sh`).

## 2. The 3 Experiments and PASS / FAIL Criteria

| Exp. | Script | Objective | Pass Criteria (PASS) |
| :--- | :--- | :--- | :--- |
| **E1** | `bench/e1_nvenc_sessions.sh` | NVENC capacity at 8× / 16× concurrent sessions, VRAM headroom, and resilience to `daemon-reload` (`#48`) | 100% stable sessions, peak `% enc < 80%` in `nvidia-smi dmon`, zero `NV_ENC_ERR_*` / false-positive OOM errors |
| **E2** | `bench/e2_hdr_color_vui.sh` | Pure headless CUDA path (no EGL/`llvmpipe`), 10-bit HDR (`BT.2100 HLG/PQ`) and SDR (`BT.709 tv`) VUI signaling | `ffprobe`/`TSDuck` confirm exact `primaries`/`transfer`/`matrix` (no SDR inheriting `bt2020`), `BME_REQUIRE_GPU=1` green |
| **E3** | `bench/e3_soak_failover.sh` | DeckLink without `--privileged`, fault isolation, and 24–27 h soak (33-bit PTS rollover) | Zero monotonic FD/RSS growth, `UdpRcvbufErrors == 0`, zero freeze at the 26.5 h rollover, stable DeckLink capture |

## 3. Usage Examples

```bash
# 1) Build both images
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .

# 2) E1 — 16 NVENC sessions (8x HDR + 8x SDR) for 60s
./bench/e1_nvenc_sessions.sh --image broadcast-multiencoder:engine --sessions 16 --codec h264 --seconds 60

# 3) E2 — Pure CUDA + HDR/SDR VUI validation
./bench/e2_hdr_color_vui.sh --image broadcast-multiencoder:engine --qa-image broadcast-multiencoder:qa

# 4) E3 — Quick soak (5 min) or full soak (27 h = 97200 s)
./bench/e3_soak_failover.sh --image broadcast-multiencoder:qa --seconds 300
```
