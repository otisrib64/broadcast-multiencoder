# PoC 03 — Single Encode Shared Across Multiple Destinations (Stages 5 & 6)

`multidestination.py` receives the program over SRT, encodes video **once** (`x264enc`) and the common-mix stereo pair **once** (`avenc_aac`, PID `0x101` = channels 1–2 by default, with priming compensation), and fans out via `tee` + `appsink` to N isolated destination pipelines. Each destination runs its own `appsrc` (2 s leaky buffer) → parser → `flvmux`/`mpegtsmux` → `rtmp2sink`/`srtsink`/`filesink` with independent failure isolation and exponential-backoff reconnection.

## How to Run

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:dev .
bash poc/03-destinations/run_stage5.sh --format p   # or i
bash poc/03-destinations/run_stage6.sh --format p   # fault isolation & reconnection
```

The Stage 5 runner starts a local MediaMTX instance (which records each incoming path as MPEG-TS), the engine with 3 destinations (`live/dest_a` and `live/dest_b` over RTMP, `live/dest_c` over SRT), and the synthetic test sender. Then, for each recording, it verifies:

- stereo channel identity (`analyze_channels.py`): channels 1 and 2 carry the expected tones with no leakage;
- A/V sync (`measure_sync.py`): `|offset| < 1 frame`;
- cadence (`verify_cadence.py`): VUI timing + PTS deviation (1 ms for SRT; 2 ms for RTMP because FLV timestamps use integer milliseconds);
- **single encode** (`compare_video.py`): per-packet video hash comparison ensuring all destinations carry the exact same encoded packets.

The Stage 6 runner additionally injects server stop/start and freeze/unfreeze faults on `dest_b` mid-stream, verifying that `dest_a` and `dest_c` drop zero frames while `dest_b` reconnects automatically on a keyframe.

## Limitations

- CPU x264 is used in this PoC; NVENC validation runs on dedicated GPU hardware.
