#!/usr/bin/env bash
# Experimento E1: rampa de sessões NVENC simultâneas + amostragem NVML (enc%, VRAM).
set -euo pipefail

IMAGE="broadcast-multiencoder:engine"
SESSIONS=8
SECONDS_RUN=30
CODEC="h264"
GPU_ID="0"
OUT_DIR="out/bench_e1"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)   IMAGE="$2"; shift 2 ;;
    --sessions) SESSIONS="$2"; shift 2 ;;
    --seconds) SECONDS_RUN="$2"; shift 2 ;;
    --codec)   CODEC="$2"; shift 2 ;;
    --gpu)     GPU_ID="$2"; shift 2 ;;
    --out)     OUT_DIR="$2"; shift 2 ;;
    *) echo "Uso: $0 [--image IMG] [--sessions N] [--seconds S] [--codec h264|hevc] [--gpu ID] [--out DIR]" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT_DIR"
command -v docker >/dev/null 2>&1 || { echo "ERRO: docker não encontrado" >&2; exit 1; }
command -v nvidia-smi >/dev/null 2>&1 || { echo "ERRO: nvidia-smi não encontrado (E1 exige GPU NVIDIA)" >&2; exit 1; }

if [[ "$CODEC" == "hevc" ]]; then
  ENC_PIPE="video/x-raw,format=P010_10LE,width=1920,height=1080,framerate=60000/1001 ! cudaupload ! nvh265enc preset=p4 bitrate=8000 gop-size=120 bframes=0 ! h265parse"
else
  ENC_PIPE="video/x-raw,format=NV12,width=1920,height=1080,framerate=60000/1001 ! cudaupload ! nvcudah264enc preset=p4 bitrate=6000 gop-size=120 b-frames=0 ! h264parse"
fi

BUFFERS=$(( SECONDS_RUN * 60 ))
DMON_LOG="${OUT_DIR}/dmon_${CODEC}_${SESSIONS}x.log"
echo "=== E1: iniciando ${SESSIONS} sessões ${CODEC} (${SECONDS_RUN}s) na GPU ${GPU_ID} ==="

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
      ${ENC_PIPE} ! fakesink sync=false \
    > "${OUT_DIR}/session_${i}.log" 2>&1 &
  pids+=("$!")
done

failed=0
for idx in "${!pids[@]}"; do
  if ! wait "${pids[$idx]}"; then
    echo "[FAIL] sessão $((idx + 1)) falhou — veja ${OUT_DIR}/session_$((idx + 1)).log" >&2
    failed=$((failed + 1))
  fi
done

kill "$DMON_PID" 2>/dev/null || true
wait "$DMON_PID" 2>/dev/null || true

max_enc=$(awk '!/^#/ && NF >= 6 { if ($6+0 > m) m = $6+0 } END { print m+0 }' "$DMON_LOG")
echo "=== E1 Resultado: falhas=${failed}/${SESSIONS} | pico_enc_pct=${max_enc}% | log=${DMON_LOG} ==="

if (( failed > 0 )); then
  echo "E1: FAIL (${failed} sessões falharam)" >&2
  exit 1
fi
if (( max_enc >= 80 )); then
  echo "E1: WARN/NO-GO (pico NVENC ${max_enc}% >= 80% — margem insuficiente para 24/7)" >&2
  exit 1
fi
echo "E1: PASS"
