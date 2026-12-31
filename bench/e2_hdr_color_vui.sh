#!/usr/bin/env bash
# Experiment E2: pure headless CUDA + VUI signaling verification (SDR BT.709 and HDR BT.2100).
# VUI (Video Usability Information) carries color primaries, transfer curve, and matrix inside
# the bitstream; HLG (Hybrid Log-Gamma, ARIB STD-B67) is the broadcast HDR transfer curve.
# Proves: raw GStreamer CUDA upload + nvh264enc/nvh265enc inside the engine image emit
# color_primaries=bt709 (SDR), color_primaries=bt2020 and color_transfer=arib-std-b67 (HDR).
# Blind spots: runs gst-launch-1.0 directly (bme-engine itself refuses HDR inputs); does not
# assert color_range, color_space (matrix), pix_fmt, or SDR color_transfer even though printed.
set -euo pipefail

ENGINE_IMAGE="broadcast-multiencoder:engine"
QA_IMAGE="broadcast-multiencoder:qa"
GPU_ID="0"
OUT_DIR="out/bench_e2"
SECONDS_RUN=5

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)    ENGINE_IMAGE="$2"; shift 2 ;;
    --qa-image) QA_IMAGE="$2"; shift 2 ;;
    --gpu)      GPU_ID="$2"; shift 2 ;;
    --out)      OUT_DIR="$2"; shift 2 ;;
    --seconds)  SECONDS_RUN="$2"; shift 2 ;;
    *) echo "Usage: $0 [--image ENGINE_IMG] [--qa-image QA_IMG] [--gpu ID] [--out DIR] [--seconds S]" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT_DIR"
ABS_OUT="$(cd "$OUT_DIR" && pwd)"
# Nominal 60 fps buffer count (~0.1% longer than 59.94 fps = 60000/1001).
BUFFERS=$(( SECONDS_RUN * 60 ))

command -v docker >/dev/null 2>&1 || { echo "ERROR: docker not found" >&2; exit 1; }

echo "=== E2.1: Generating SDR sample (NV12 BT.709 tv -> nvh264enc -> TS) ==="
docker run --rm --gpus "device=${GPU_ID}" \
  -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
  -e BME_REQUIRE_GPU=1 \
  -v "${ABS_OUT}:/out" \
  "$ENGINE_IMAGE" \
  gst-launch-1.0 -e \
    videotestsrc num-buffers="${BUFFERS}" pattern=smpte ! \
    "video/x-raw,format=NV12,width=1920,height=1080,framerate=60000/1001,colorimetry=bt709" ! \
    cudaupload ! nvh264enc preset=p5 bitrate=6000 gop-size=120 bframes=0 ! \
    h264parse config-interval=1 ! mpegtsmux alignment=7 ! filesink location=/out/e2_sdr.ts

echo "=== E2.2: Generating HDR HLG 10-bit sample (P010_10LE BT.2100 HLG -> nvh265enc -> TS) ==="
docker run --rm --gpus "device=${GPU_ID}" \
  -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
  -e BME_REQUIRE_GPU=1 \
  -v "${ABS_OUT}:/out" \
  "$ENGINE_IMAGE" \
  gst-launch-1.0 -e \
    videotestsrc num-buffers="${BUFFERS}" pattern=smpte ! \
    "video/x-raw,format=P010_10LE,width=1920,height=1080,framerate=60000/1001,colorimetry=bt2100-hlg" ! \
    cudaupload ! nvh265enc preset=p5 bitrate=12000 gop-size=120 bframes=0 ! \
    h265parse config-interval=1 ! mpegtsmux alignment=7 ! filesink location=/out/e2_hdr_hlg.ts

echo "=== E2.3: Inspecting VUI/Colorimetry via ffprobe ==="
for f in e2_sdr.ts e2_hdr_hlg.ts; do
  echo "--- ${f} ---"
  docker run --rm -v "${ABS_OUT}:/out:ro" "$QA_IMAGE" \
    ffprobe -v error -select_streams v:0 \
      -show_entries stream=codec_name,profile,pix_fmt,width,height,color_range,color_space,color_transfer,color_primaries \
      -of default=noprint_wrappers=1 "/out/${f}" | tee "${ABS_OUT}/${f}.probe.txt"
done

# Pass criteria: only primaries (SDR/HDR) and HLG transfer (HDR) are asserted below.
grep -q "color_primaries=bt709" "${ABS_OUT}/e2_sdr.ts.probe.txt" || { echo "E2 FAIL: SDR missing bt709" >&2; exit 1; }
grep -q "color_primaries=bt2020" "${ABS_OUT}/e2_hdr_hlg.ts.probe.txt" || { echo "E2 FAIL: HDR missing bt2020" >&2; exit 1; }
grep -q "color_transfer=arib-std-b67" "${ABS_OUT}/e2_hdr_hlg.ts.probe.txt" || { echo "E2 FAIL: HDR HLG missing arib-std-b67" >&2; exit 1; }

echo "E2: PASS (pure headless CUDA + SDR BT.709 and HDR HLG BT.2100 VUI verified)"
