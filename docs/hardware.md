# Hardware

For definitions of SDI, DeckLink, chroma subsampling, and interlacing terms, see the [glossary](glossary.md).

## What has been tested

| | Status |
|---|---|
| NVIDIA RTX 4070 Ti (12 GB) | 8 programs at 1080p59.94 at the same time (H.264 with preset `p4`, H.265, or AV1), and 4 programs for 27 h ([measurements](measurements.md)) |
| CPU only (OpenH264) | Works: 0.5–0.75 core per program at 1080p59.94 on a laptop |
| Other NVENC cards | Expected to work, not tested |
| Blackmagic DeckLink | Experimental GStreamer branches constructed in software. No physical capture results |

Have another card? [A report](../CONTRIBUTING.md) helps, even when everything works.

## Sizing

In the eight-channel SRT baseline, per 1080p59.94 program on the RTX 4070 Ti: about 0.25 CPU core, 650 MB of memory, and 0.5 GB of GPU memory. Each video profile takes one NVENC session, and GeForce cards limit how many can run at once: 12 with driver 620.70, measured. Older drivers allow fewer. The RTX 4070 Ti runs out of encoding power before that, so [plan for 7 programs in H.264 with `p5`, or 8 with `p4`](measurements.md#how-many-fit-on-one-rtx-4070-ti). Sharing a profile between destinations takes no extra session.

## Input formats

| Input | Decoded by |
|---|---|
| H.264 4:2:0 8-bit | The GPU |
| H.264 4:2:2 or 10-bit | The CPU: the RTX 4070 Ti does not decode it |
| H.265 4:2:0, 8 or 10 bits | The GPU |
| H.265 4:2:2 | The CPU |

The engine chooses by itself. Leave spare CPU for programs in the CPU rows. Whatever comes in, the output is 4:2:0 8-bit. NVIDIA announces 4:2:2 decoding for the RTX 50; not tested here.

## 1080i

**NVIDIA cards from the Turing generation (2018) to the RTX 40 cannot encode interlaced video.** The dangerous part is how it fails: on the RTX 4070 Ti, GStreamer accepts 1080i, reports no error, and weaves both fields into progressive frames, with combing on every movement.

So the engine refuses `interlaced: preserve` with 1080i input on NVENC. Use `deinterlace`: 1080i59.94 becomes 1080p59.94, one frame per field, with all the motion kept.

NVIDIA announces interlaced H.264 for the Blackwell generation (RTX 50). Nobody has tested it here.

## Preparing a Linux server

Tested with Ubuntu 26.04. `bench/host_preflight.sh` checks the list below without changing anything.

1. Install the NVIDIA driver and the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html). Containers need no `--privileged`.
2. Make Docker use `cgroupfs`: with systemd cgroups, a `systemctl daemon-reload` can [take the GPU away from running containers](https://github.com/NVIDIA/nvidia-container-toolkit/issues/48). In `/etc/docker/daemon.json`:
   ```json
   { "exec-opts": ["native.cgroupdriver=cgroupfs"] }
   ```
3. Raise the UDP buffers for SRT:
   ```bash
   sudo sysctl -w net.core.rmem_max=104857600 net.core.wmem_max=104857600
   ```

## Qualifying your machine

[`bench/`](../bench/README.md) has the tools: function, density, endurance, color, and picture quality.

## DeckLink qualification

The target is four SDI inputs on Duo 2 or eight on Quad 2. The Quad 2 has eight configurable 3G-SDI connectors up to 1080p60. Plan a separate capture path for UHD. On both cards, pairs of sub-devices can share a hardware profile. A profile change can affect another program. [Blackmagic specifications](https://www.blackmagicdesign.com/products/decklink/techspecs) and [device profiles](https://sdk-doc.blackmagicdesign.com/decklink-sdk/HighLevel/profiles.html)

The engine uses [GStreamer video](https://gstreamer.freedesktop.org/documentation/decklink/decklinkvideosrc.html) and [embedded audio](audio-matrix.md#embedded-sdi) on the same device number. It requests auto detection, drops no-signal frames and resets recovery on signal loss. The configured canvas fixes the expected format. An incompatible source can fail negotiation. There is no general format-switch policy or physical SDI playout pipeline.

At SDK level, check input detection support before enabling format notifications. VideoInputFormatChanged reports format changes. VideoInputFrameArrived can carry audio alone. Check the video pointer and no-source flag before counting recovered pictures. A hardware arrival timestamp measures intervals on its device. Absolute cross-device alignment needs an established clock relationship. [Callbacks](https://sdk-doc.blackmagicdesign.com/decklink-sdk/DeckLinkAPI/interfaces/idecklinkinputcallback.html), [flags](https://sdk-doc.blackmagicdesign.com/decklink-sdk/DeckLinkAPI/enums/bmdframeflags.html) and [timestamps](https://sdk-doc.blackmagicdesign.com/decklink-sdk/DeckLinkAPI/interfaces/idecklinkvideoinputframe.html)

| Test | Evidence to retain |
|---|---|
| Inventory and startup | Driver, firmware, card identity, physical connector to sub-device map and duplex profile after reboot. Verify access in the target VM and container. Check that two programs cannot claim the same port unnoticed |
| Single port | Match counters in 1080p59.94 and 1080i59.94, field order, 16 unique PCM tones and A/V markers. Compare capture timestamps, queue depth and decoded output |
| Signal transitions | Pull and restore cable, change scan and rate, inject short relocks and audio-only loss. Record signal, first usable picture, actual frozen position, return count, sound and downstream continuity |
| Shared resources | Start all 4 and 8 inputs in turn. Restart one engine and disconnect one cable while measuring the other programs. Track PCIe throughput, CPU, RAM, GPU, VRAM and late blocks for the [distribution cases](architecture.md#capacity-model) |

The DeckLink session listens for bus errors and EOS. It bypasses SRT inactivity timeouts. Include a stalled capture with no error message to establish whether the device resumes or requires reopening. [Ingest supervision](../crates/engine/src/input/ingest.rs)

## Candidate native host

Evaluate Ubuntu Server LTS with a separate systemd instance, environment, state directory, port and restart policy per program. Keep control as a separate service. This simplifies direct device access, driver diagnostics and NIC timestamps. Reproduce the restricted media dependency set on the host before switching deployment. Docker remains the existing packaged path. Do not enable CPU fallback. Prefer two independent hosts with independent capture, power and network for redundancy.

Check the exact board, CPU, firmware and occupied M.2 slots before sizing. The [Quad 2](https://www.blackmagicdesign.com/products/decklink/techspecs) needs Gen2 x8. On the [ProArt X870E-Creator WiFi](https://dlcdnets.asus.com/pub/ASUS/mb/SocketAM5/ProArt_X870E-CREATOR_WIFI/E23930_ProArt_X870E-CREATOR_WIFI_EM_WEB.pdf), enabling M.2_2 can reduce the second CPU slot to x4. Evaluate x8/x8 with that socket empty on a compatible Ryzen 9000. Inspect negotiated link widths under load, GPU thickness, airflow, DIMM qualification, ECC error reporting in Linux and concurrent 10 GbE traffic. None of this host configuration has been qualified.

The [RTX 5070 Ti](https://www.nvidia.com/en-us/geforce/graphics-cards/50-series/rtx-5070-family/) is a candidate with two physical NVENC engines. Benchmark driver session policy, aggregate throughput per codec and preset, GPU memory, copy traffic, jitter and thermal throttling separately. Compare an RTX professional card under the same workload. A successful session allocation says little about sustained frame deadlines.
