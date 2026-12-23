#!/usr/bin/env bash
# Experiment E1: concurrent CBR NVENC session ramp + NVML sampling (enc%, VRAM MB).
# Default targets 4 simultaneous 1080p59.94 CBR sessions (RTX 4070 Ti operational baseline);
# pass --sessions 8 or 16 to measure scaling headroom.
# Pass --probe-interlaced to test whether the host GPU/driver accepts interlaced NVENC (Ada vs. Blackwell).
set -euo pipefail

IMAGE="broadcast-multiencoder:engine"
SESSIONS=4
SECONDS_RUN=30
CODEC="h264"
BITRATE_KBPS=6000
GPU_ID="0"
OUT_DIR="out/bench_e1"
PROBE_INTERLACED=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)            IMAGE="$2"; shift 2 ;;
    --sessions)         SESSIONS="$2"; shift 2 ;;
    --seconds)          SECONDS_RUN="$2"; shift 2 ;;
    --codec)            CODEC="$2"; shift 2 ;;
    --bitrate-kbps)     BITRATE_KBPS="$2"; shift 2 ;;
    --gpu)              GPU_ID="$2"; shift 2 ;;
    --out)              OUT_DIR="$2"; shift 2 ;;
    --probe-interlaced) PROBE_INTERLACED=1; shift ;;
    *) echo "Usage: $0 [--image IMG] [--sessions N] [--seconds S] [--codec h264|hevc] [--bitrate-kbps K] [--gpu ID] [--out DIR] [--probe-interlaced]" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT_DIR"
command -v docker >/dev/null 2>&1 || { echo "ERROR: docker not found" >&2; exit 1; }
command -v nvidia-smi >/dev/null 2>&1 || { echo "ERROR: nvidia-smi not found (E1 requires an NVIDIA GPU)" >&2; exit 1; }

detect_encoder() {
  local preferred="$1" fallback="$2"
  if docker run --rm --gpus "device=${GPU_ID}" \
      -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
      -e BME_REQUIRE_GPU=1 "$IMAGE" gst-inspect-1.0 "$preferred" >/dev/null 2>&1; then
    echo "$preferred"
  else
    echo "$fallback"
  fi
}

if [[ "$CODEC" == "hevc" ]]; then
  ENC_ELEM="$(detect_encoder nvcudah265enc nvh265enc)"
  ENC_CAPS="video/x-raw,format=P010_10LE,width=1920,height=1080,framerate=60000/1001"
  PARSE_ELEM="h265parse"
else
  ENC_ELEM="$(detect_encoder nvcudah264enc nvh264enc)"
  ENC_CAPS="video/x-raw,format=NV12,width=1920,height=1080,framerate=60000/1001"
  PARSE_ELEM="h264parse"
fi

if (( PROBE_INTERLACED == 1 )); then
  echo "=== E1 Interlace Probe: testing 1080i59.94 interleaved input with ${ENC_ELEM} ==="
  set +e
  docker run --rm --gpus "device=${GPU_ID}" \
    -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
    -e BME_REQUIRE_GPU=1 "$IMAGE" \
    gst-launch-1.0 -e \
      videotestsrc num-buffers=120 pattern=smpte ! \
      "video/x-raw,format=NV12,width=1920,height=1080,framerate=30000/1001,interlace-mode=interleaved" ! \
      cudaupload ! "${ENC_ELEM}" rc-mode=cbr bitrate="${BITRATE_KBPS}" gop-size=60 ! \
      "${PARSE_ELEM}" ! fakesink sync=false \
    > "${OUT_DIR}/interlace_probe.log" 2>&1
  probe_rc=$?
  set -e
  if (( probe_rc == 0 )); then
    echo "[RESULT] Interlaced NVENC probe PASSED on ${ENC_ELEM} — inspect ${OUT_DIR}/interlace_probe.log and verify SPS field flags with ffprobe."
  else
    echo "[RESULT] Interlaced NVENC probe FAILED (rc=${probe_rc}) on ${ENC_ELEM} — expected on Ada Lovelace (NV_ENC_CAPS_SUPPORT_FIELD_ENCODING=0); see ${OUT_DIR}/interlace_probe.log."
  fi
  exit 0
fi

BUFFERS=$(( SECONDS_RUN * 60 ))
DMON_LOG="${OUT_DIR}/dmon_${CODEC}_${SESSIONS}x.log"
echo "=== E1: starting ${SESSIONS} CBR ${CODEC} sessions (${ENC_ELEM}, ${BITRATE_KBPS} kbps, ${SECONDS_RUN}s) on GPU ${GPU_ID} ==="

nvidia-smi dmon -i "$GPU_ID" -s pucm -d 1 -c $(( SECONDS_RUN + 5 )) > "$DMON_LOG" 2>&1 &
DMON_PID=$!

pids=()
for i in $(seq 1 "$SESSIONS"); do
  docker run --rm --gpus "device=${GPU_ID}" \
    -e NVIDIA_DRIVER_CAPABILITIES=compute,video,utility \
    -e BME_REQUIRE_GPU=1 \
    "$IMAGE" \
    gst-launch-1.0 -q \
      videotestsrc is-live=true num-buffers="${BUFFERS}" pattern=smpte ! \
      "${ENC_CAPS}" ! cudaupload ! \
      "${ENC_ELEM}" preset=p5 rc-mode=cbr bitrate="${BITRATE_KBPS}" gop-size=120 ! \
      "${PARSE_ELEM}" ! fakesink sync=false \
    > "${OUT_DIR}/session_${i}.log" 2>&1 &
  pids+=("$!")
done

failed=0
for idx in "${!pids[@]}"; do
  if ! wait "${pids[$idx]}"; then
    echo "[FAIL] session $((idx + 1)) failed — see ${OUT_DIR}/session_$((idx + 1)).log" >&2
    failed=$((failed + 1))
  fi
done

kill "$DMON_PID" 2>/dev/null || true
wait "$DMON_PID" 2>/dev/null || true

# Dynamically locate the 'enc' and 'fb' (VRAM MB) columns from the nvidia-smi dmon header.
read -r max_enc max_fb < <(awk '
  /^# *gpu/ {
    for (i = 1; i <= NF; i++) {
      if ($i == "enc") enc_col = i - 1
      if ($i == "fb")  fb_col  = i - 1
    }
    next
  }
  /^#/ || NF == 0 { next }
  {
    if (enc_col > 0 && $(enc_col)+0 > me) me = $(enc_col)+0
    if (fb_col  > 0 && $(fb_col)+0  > mf) mf = $(fb_col)+0
  }
  END { printf "%d %d\n", me+0, mf+0 }
' "$DMON_LOG")

echo "=== E1 Result: failed=${failed}/${SESSIONS} | peak_enc_pct=${max_enc}% | peak_vram_mb=${max_fb}MB | log=${DMON_LOG} ==="

if (( failed > 0 )); then
  echo "E1: FAIL (${failed} sessions failed)" >&2
  exit 1
fi
if (( max_enc >= 80 )); then
  echo "E1: WARN/NO-GO (peak NVENC ${max_enc}% >= 80% — insufficient headroom for 24/7 operation)" >&2
  exit 1
fi
echo "E1: PASS"
