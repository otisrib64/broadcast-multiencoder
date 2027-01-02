# Qualifying your hardware

Prepare the server first ([hardware guide](../docs/hardware.md#preparing-a-linux-server)), then check it without changing anything:

```bash
./bench/host_preflight.sh
```

The first five tests drive the real engine and live with the end-to-end tests. They run on the host or in the QA image, and `BME_ENGINE` selects the engine binary, or a wrapper that runs the production image.

| Experiment | Command | Pass |
|---|---|---|
| Function on NVENC | `python3 tests/e2e/run.py --encoder nvenc` (add `--gpus all` with the NVIDIA Container Toolkit in Docker) | Every scenario passes, including the scan type of the output |
| Options together: rasters, scan, frame rates, 8 or 16 channels, mapping, delays, codecs | `python3 tests/e2e/combinations.py --jobs 4 [--sources DIR]` | `"failed": 0` |
| Five programs over the network, sent and checked by another machine | `python3 tests/e2e/far_end.py --help` | `summary.json` says `passed` |
| Density and latency | `python3 tests/e2e/bench.py --encoder nvenc --engines 8` | No dropped frame, no destination failure |
| Endurance | `python3 tests/e2e/soak.py --out DIR --encoder nvenc --seconds 97200` | `summary.json` says `passed` |
| Color signaling (SDR and HLG) | `bench/e2_hdr_color_vui.sh --image ENGINE --qa-image QA` | Script asserts `bt709` primaries (SDR), `bt2020` primaries and `arib-std-b67` transfer (HLG). Inspect printed matrix, range, and pixel format manually |
| Picture quality at the same bitrate | `bench/e4_picture_quality.sh CLIP.y4m...` | Close to the OBS-like reference |

Two more tools look at one program from the inside. They need only Python, FFmpeg and the GStreamer tools:

- `bench/fanout_cost.py --destinations 1 4 8 32` adds up the CPU time of every engine thread.
- `bench/aac_identical.sh` proves that the patched AAC encoder of the production image gives the same bytes as the original one, and shows the CPU each takes.
- `bench/shared_audio_on_air.py` splits and joins shared AAC encodes on air and checks the recordings.

Recordings take several GB: point `BME_E2E_OUT` at a disk, not at a `tmpfs`. Keep the machine otherwise idle, because a test sender that falls behind real time looks exactly like an engine that drops frames.

Our results: [measurements](../docs/measurements.md). [Tell us yours](../CONTRIBUTING.md).
