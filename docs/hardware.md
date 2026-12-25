# Hardware

## What has been tested

| | Status |
|---|---|
| NVIDIA RTX 4070 Ti (12 GB) | 8 programs at 1080p59.94 at the same time, and 4 programs for 27 h ([measurements](measurements.md)) |
| CPU only (OpenH264) | Works: 0.5–0.75 core per program at 1080p59.94 on a laptop |
| Other NVENC cards | Expected to work, not tested |
| Blackmagic DeckLink | Not implemented yet |

Have another card? [A report](../CONTRIBUTING.md) helps, even when everything works.

## Sizing

Per 1080p59.94 program on the RTX 4070 Ti: about 0.25 CPU core, 650 MB of memory, and 0.5 GB of GPU memory. Each video profile takes one NVENC session, and GeForce cards limit how many can run at once: 12 with driver 620.70, measured. Older drivers allow fewer. The RTX 4070 Ti runs out of encoding power before that, so [plan for 8 programs](measurements.md#how-many-fit-on-one-rtx-4070-ti). Sharing a profile between destinations takes no extra session.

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
