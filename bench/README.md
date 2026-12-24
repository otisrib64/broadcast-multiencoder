# Hardware Qualification

Reproducible scripts to validate real target hardware before promoting the production engine (`v1.0.0`).
Results on the RTX 4070 Ti: [audit](../docs/audit-2026-12.md#gpu). DeckLink and Blackwell have not been tested.

## Reference Hardware Target

| Component | Initial Lab Target | Expansion / Future Target |
|---|---|---|
| OS | Ubuntu Server 26.04 LTS | — |
| Virtualization | Linux VM on Proxmox with PCIe VFIO GPU passthrough | Bare-metal or Proxmox HA cluster |
| GPU | NVIDIA RTX 4070 Ti 12 GB (Ada Lovelace, dual 8th-gen NVENC) | NVIDIA Blackwell (9th-gen NVENC: native 4:2:2 + H.264 interlaced) |
| SDI Capture | Blackmagic DeckLink Duo 2 (4× 3G-SDI) | Blackmagic DeckLink Quad 2 (8× 3G-SDI) |
| Initial Workload | 4 simultaneous independent programs, 8 discrete audio channels/program, 1080i/1080p, CBR | 8+ programs, 16–64 discrete channels, HDR/4K/ST 2110 |

## 1. Linux Host Prerequisites

Before anything else, run the read-only preflight audit inside the Ubuntu Server 26.04 VM:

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

## 2. Experiments

The first two drive the real engine, so they live with the end-to-end tests. `BME_ENGINE` selects the binary or a wrapper that runs the production image.

| Experiment | Command | Pass |
|---|---|---|
| Function on NVENC | `python3 tests/e2e/run.py --encoder nvenc` | Every scenario passes, including the scan type of the output |
| Density and latency | `python3 tests/e2e/bench.py --encoder nvenc --engines 8` | No dropped frame, no destination failure |
| Endurance | `python3 tests/e2e/soak.py --encoder nvenc --seconds 97200` | `summary.json` says `passed` |
| Color signaling (SDR and HLG) | `bench/e2_hdr_color_vui.sh --image ENGINE --qa-image QA` | Primaries, transfer, and matrix as sent |
| Picture quality at the same bitrate | `bench/e4_picture_quality.sh CLIP.y4m...` | Close to the OBS-like reference |

DeckLink access without `--privileged`:

```bash
docker run --rm --cap-drop=ALL --security-opt no-new-privileges:true --device /dev/blackmagic/io0 \
  -v /usr/lib/libDeckLinkAPI.so:/usr/lib/libDeckLinkAPI.so:ro broadcast-multiencoder:qa gst-inspect-1.0 decklinkvideosrc
```
