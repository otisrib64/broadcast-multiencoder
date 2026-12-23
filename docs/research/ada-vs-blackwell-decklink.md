# Research: NVIDIA Ada Lovelace vs. Blackwell, Proxmox VFIO, and DeckLink Duo 2 / Quad 2

Legend: **[P]** proven in this repo · **[E]** expected (from vendor documentation) · **[O]** open (unverified on real hardware)

**Status warning:** Nothing in this document has been executed on physical GPU or SDI hardware yet. Every hardware capability listed below as `[E]` comes from official NVIDIA / Blackmagic documentation and **must be verified empirically** on the Proxmox Ubuntu Server 26.04 LTS VM via `bench/host_preflight.sh` and `bench/e1..e4`.

---

## 1. Reference Hardware & Test Environment

| Layer | Initial Target (Lab / Phase 1–2) | Future Expansion Path |
|---|---|---|
| Host OS | Ubuntu Server 26.04 LTS | — |
| Virtualization | Linux VM on Proxmox with PCIe VFIO GPU passthrough | Bare-metal Linux or Proxmox HA |
| GPU | NVIDIA RTX 4070 Ti 12 GB (**Ada Lovelace**) | NVIDIA **Blackwell** (RTX 50 / RTX PRO) |
| SDI Capture | Blackmagic **DeckLink Duo 2** (4× 3G-SDI) | Blackmagic **DeckLink Quad 2** (8× 3G-SDI) |
| Initial Workload | 4 independent programs × 8 discrete audio channels, 1080i/1080p, CBR | 8+ programs × 16–64 channels, HDR/4K/ST 2110 |

---

## 2. Ada Lovelace (RTX 4070 Ti 12 GB) vs. Blackwell NVENC

| Capability | Ada Lovelace (RTX 4070 Ti 12 GB) | Blackwell (Video Codec SDK ≥ 13.0) | Impact on `broadcast-multiencoder` |
|---|---|---|---|
| **NVENC Generation** | 8th Gen (**dual physical NVENC units** on RTX 4070 Ti) `[E]` | 9th Gen (1–3+ NVENC units depending on SKU) `[E]` | Dual NVENC on RTX 4070 Ti gives strong 1080p CBR throughput headroom for 4+ sessions `[E]` |
| **VRAM** | 12 GB GDDR6X `[E]` | SKU-dependent (12–96 GB) `[E]` | Must measure VRAM/session under 4× and 8× runs via `bench/e1_nvenc_sessions.sh` `[O]` |
| **Native 4:2:2 Encode / Decode** | **NOT supported** in NVENC/NVDEC (4:2:0 & 4:4:4 only) `[E]` | **Native 4:2:2** 8-bit & 10-bit H.264/HEVC encode & decode in SDK 13.0 `[E]` | DeckLink SDI delivers 4:2:2 (`UYVY`/`v210`). Ada requires explicit CUDA 4:2:2→4:2:0 (`yuv420`) conversion before NVENC; Blackwell unlocks native `chroma: yuv422` once GStreamer `nvcodec` support is verified `[O]` |
| **Native Interlaced (Field) H.264 Encode** | **NOT supported** natively (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0` since Turing, including Ampere & Ada) `[E]` | Video Codec SDK 13.0 Release Notes announce **H.264 interlaced encoding support** on Blackwell `[E]` | **Critical architectural constraint for 1080i on RTX 4070 Ti** (see Section 3 below); GStreamer `nvcodec` exposure of SDK 13.0 interlaced encoding on Blackwell is **unverified** `[O]` |
| **Concurrent GeForce NVENC Sessions** | Official NVIDIA baseline: **8 concurrent sessions** (driver ≥ 550.54.14; newer driver/SDK 13.0 reports up to 12) `[E]` | GeForce capped (8–12); RTX PRO / datacenter unrestricted `[E]` | 4 programs × 1 shared video profile = **4 sessions** (comfortably below 8). Confirm empirically with `bench/e1_nvenc_sessions.sh` `[O]` |

---

## 3. Critical Constraint: 1080i Without Mandatory Conversion vs. Ada Lovelace Silicon

The operational requirements call for supporting both **1080i and 1080p without mandatory conversions**, while the Zero-GPL production image prohibits `x264enc`.

This creates a **hard silicon conflict on the RTX 4070 Ti (Ada Lovelace)** that Opus 5.6 must address empirically on the Proxmox VM:

1. **Verify empirically first:** Run `./bench/e1_nvenc_sessions.sh --probe-interlaced` on the RTX 4070 Ti to confirm `nvcudah264enc` / `nvh264enc` behavior with `interlace-mode=interleaved` input (`[O]`).
2. **Expected outcome on Ada Lovelace (`[E]`):** NVENC rejects true field-based interlaced H.264 (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING == 0`).
3. **Engineering options (never silently convert behind the operator's back):**
   - **Option A — Explicit operator-configured deinterlacing on Ada (`interlaced: deinterlace`):** Deinterlace 1080i59.94 → 1080p59.94 on GPU (`cudadeinterlace` or `deinterlace` mode=yadif/greedyl) before NVENC. Preserves full 59.94 motion cadence and runs 100% Zero-GPL on Ada, at the cost of delivering 1080p instead of 1080i.
   - **Option B — Native hardware interlaced H.264 on Blackwell (`interlaced: preserve`):** Validate NVIDIA Video Codec SDK ≥ 13.0 + GStreamer ≥ 1.28 `nvcodec` on real Blackwell hardware. Note: even if NVENCODE SDK 13.0 supports it, check whether upstream GStreamer `gst-plugins-bad` (`nvcodec`) exposes the interlaced field-mode caps and properties yet (`[O]`).
   - **Option C — Interlaced passthrough / alternate LGPL/MIT encoder evaluation:** Evaluate whether any Zero-GPL software encoder (e.g., SVT-AV1 does not do interlaced; OpenH264 lacks broadcast MBAFF/PAFF) or hardware transcode card is viable — currently **no Zero-GPL software H.264 interlaced encoder matches `x264` broadcast quality** (`[E]`).
4. **Configuration contract already preserves both paths:** `VideoProfile.interlaced` (`preserve` | `deinterlace`) and `VideoProfile.chroma` (`yuv420` | `yuv422` | `yuv444`) are modeled in `crates/core/src/config.rs` without locking the architecture to Ada's limitations.

---

## 4. Proxmox VM + PCIe VFIO Passthrough Risks

Running RTX 4070 Ti + DeckLink Duo 2 inside a Proxmox Ubuntu Server 26.04 LTS VM introduces hypervisor-specific failure modes to validate before 24/7 operation (`[O]`):

- **IOMMU group isolation:** Verify that the RTX 4070 Ti (GPU + HD Audio function) and DeckLink Duo 2 sit in clean, separate IOMMU groups (`q35` machine type + OVMF UEFI, `intel_iommu=on` / `amd_iommu=on`).
- **Host driver binding:** Blacklist `nouveau` and bind GPU PCI IDs to `vfio-pci` on the Proxmox host so the host never grabs the card before the VM boots.
- **DMA & PCIe link width:** `bench/host_preflight.sh` now prints `pcie.link.gen.current` and `pcie.link.width.current` — verify the VM sees full expected PCIe bandwidth (no accidental Gen1/x1 fallback).
- **Docker `cgroupfs` (`nvidia-container-toolkit#48`):** Configure Docker inside the VM with `"exec-opts": ["native.cgroupdriver=cgroupfs"]` so `systemctl daemon-reload` during Ubuntu security updates never revokes `/dev/nvidia*` from running program containers.
- **MSI interrupts & CPU pinning:** Pin vCPUs and verify zero audio/SDI drops under concurrent 4× encode + SRT network load (`bench/e3_soak_failover.sh`).

---

## 5. Blackmagic DeckLink Duo 2 → Quad 2 Scaling Path

- **DeckLink Duo 2:** 4 independent bidirectional 3G-SDI connectors (`1080p60` / `1080i59.94`, up to 16 embedded audio channels per connector) `[E]`. Maps 1:1 to our initial operational target of **4 simultaneous independent programs × 8 discrete audio channels** (`/dev/blackmagic/io0..3`, 1 device passed into 1 Docker container without `--privileged`).
- **DeckLink Quad 2:** 8 independent bidirectional 3G-SDI connectors (`1080p60` / `1080i59.94`) `[E]`. Direct drop-in expansion to 8 programs without changing container topology, audio bus (`AudioBusSpec` supports up to 64 channels), or `bme-control`.
- **License boundary:** Blackmagic Desktop Video drivers (`libDeckLinkAPI.so`) are proprietary and **never** bundled in `Dockerfile.engine`; they are bind-mounted `:ro` from the Ubuntu VM host.
