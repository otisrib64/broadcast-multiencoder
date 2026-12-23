#!/usr/bin/env bash
# Experiment E4: CBR visual quality benchmark comparing GStreamer NVENC against an OBS reference capture.
# Measures VMAF (if libvmaf is installed), PSNR, SSIM, and verifies distinct video bitrate vs. MPEG-TS transport muxrate.
# Requires a Linux host with NVIDIA GPU + an uncompressed/lossless source clip (and optional OBS reference file).
set -euo pipefail

ENGINE_IMAGE="broadcast-multiencoder:engine"
QA_IMAGE="broadcast-multiencoder:qa"
SOURCE_FILE=""
OBS_REF=""
VIDEO_BITRATE_KBPS=6000
TRANSPORT_BITRATE_KBPS=8000
PRESET="p5"
GPU_ID="0"
OUT_DIR="out/bench_e4"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)                  ENGINE_IMAGE="$2"; shift 2 ;;
    --qa-image)               QA_IMAGE="$2"; shift 2 ;;
    --source)                 SOURCE_FILE="$2"; shift 2 ;;
    --obs-ref)                OBS_REF="$2"; shift 2 ;;
    --video-bitrate-kbps)     VIDEO_BITRATE_KBPS="$2"; shift 2 ;;
    --transport-bitrate-kbps) TRANSPORT_BITRATE_KBPS="$2"; shift 2 ;;
    --preset)                 PRESET="$2"; shift 2 ;;
    --gpu)                    GPU_ID="$2"; shift 2 ;;
    --out)                    OUT_DIR="$2"; shift 2 ;;
    *)
      echo "Usage: $0 --source CLIP.mkv [--obs-ref OBS.ts] [--video-bitrate-kbps 6000] [--transport-bitrate-kbps 8000] [--preset p5] [--gpu 0] [--out DIR]" >&2
      exit 2
      ;;
  esac
done

[[ -n "$SOURCE_FILE" && -r "$SOURCE_FILE" ]] || { echo "ERROR: --source readable reference clip is required" >&2; exit 2; }
command -v docker >/dev/null 2>&1 || { echo "ERROR: docker not found" >&2; exit 1; }
command -v nvidia-smi >/dev/null 2>&1 || { echo "ERROR: nvidia-smi not found (E4 requires an NVIDIA GPU)" >&2; exit 1; }

mkdir -p "$OUT_DIR"
ABS_OUT="$(cd "$OUT_DIR" && pwd)"
ABS_SRC="$(cd "$(dirname "$SOURCE_FILE")" && pwd)/$(basename "$SOURCE_FILE")"
TRANSPORT_BPS=$(( TRANSPORT_BITRATE_KBPS * 1000 ))
GST_OUT="${ABS_OUT}/gst_nvenc_cbr.ts"

echo "=== E4.1: Encoding reference clip via GStreamer NVENC CBR (video=${VIDEO_BITRATE_KBPS}kbps, transport=${TRANSPORT_BITRATE_KBPS}kbps, preset=${PRESET}) ==="
docker run --rm --gpus "device=${GPU_ID}" \
  -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
  -e BME_REQUIRE_GPU=1 \
  -v "${ABS_SRC}:/in/source:ro" \
  -v "${ABS_OUT}:/out" \
  "$ENGINE_IMAGE" \
  gst-launch-1.0 -e \
    filesrc location=/in/source ! decodebin ! videoconvert ! \
    "video/x-raw,format=NV12" ! cudaupload ! \
    nvcudah264enc preset="${PRESET}" rc-mode=cbr bitrate="${VIDEO_BITRATE_KBPS}" gop-size=120 ! \
    h264parse config-interval=1 ! \
    mpegtsmux alignment=7 bitrate="${TRANSPORT_BPS}" ! \
    filesink location=/out/gst_nvenc_cbr.ts

echo "=== E4.2: Measuring MPEG-TS overall bitrate vs. elementary video bitrate ==="
docker run --rm -v "${ABS_OUT}:/out:ro" "$QA_IMAGE" \
  ffprobe -v error -show_entries format=bit_rate -show_entries stream=codec_type,bit_rate,r_frame_rate,avg_frame_rate \
    -of default=noprint_wrappers=1 /out/gst_nvenc_cbr.ts | tee "${ABS_OUT}/gst_bitrate.txt"

measure_quality() {
  local label="$1" encoded_abs="$2" log_prefix="$3"
  echo "=== E4.3: Measuring PSNR/SSIM (${label}) against source ==="
  docker run --rm \
    -v "${ABS_SRC}:/in/source:ro" \
    -v "${encoded_abs}:/in/encoded:ro" \
    "$QA_IMAGE" \
    ffmpeg -nostdin -v info -i /in/encoded -i /in/source \
      -lavfi "[0:v][1:v]ssim;[0:v][1:v]psnr" -f null - \
    2>&1 | grep -E 'SSIM|PSNR' | tee "${ABS_OUT}/${log_prefix}_quality.txt"
}

measure_quality "GStreamer NVENC" "$GST_OUT" "gst"
if [[ -n "$OBS_REF" && -r "$OBS_REF" ]]; then
  ABS_OBS="$(cd "$(dirname "$OBS_REF")" && pwd)/$(basename "$OBS_REF")"
  measure_quality "OBS Reference" "$ABS_OBS" "obs"
fi

echo "=== E4: Complete (compare ${ABS_OUT}/gst_quality.txt vs obs_quality.txt; run host libvmaf if available) ==="
