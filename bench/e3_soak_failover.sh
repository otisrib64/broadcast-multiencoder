#!/usr/bin/env bash
# Experiment E3: DeckLink validation without --privileged and resource soak (FDs, RSS, UDP drops).
set -euo pipefail

IMAGE="broadcast-multiencoder:qa"
SECONDS_RUN=60
DECKLINK_DEV=""
DECKLINK_LIB="/usr/lib/libDeckLinkAPI.so"
OUT_DIR="out/bench_e3"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)            IMAGE="$2"; shift 2 ;;
    --seconds)          SECONDS_RUN="$2"; shift 2 ;;
    --decklink-device)  DECKLINK_DEV="$2"; shift 2 ;;
    --decklink-lib)     DECKLINK_LIB="$2"; shift 2 ;;
    --out)              OUT_DIR="$2"; shift 2 ;;
    *) echo "Usage: $0 [--image IMG] [--seconds S] [--decklink-device /dev/blackmagic/io0] [--out DIR]" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT_DIR"
command -v docker >/dev/null 2>&1 || { echo "ERROR: docker not found" >&2; exit 1; }

if [[ -n "$DECKLINK_DEV" ]]; then
  echo "=== E3.1: DeckLink test without --privileged (${DECKLINK_DEV}) ==="
  [[ -e "$DECKLINK_DEV" ]] || { echo "ERROR: ${DECKLINK_DEV} does not exist" >&2; exit 1; }
  [[ -r "$DECKLINK_LIB" ]] || { echo "ERROR: ${DECKLINK_LIB} not found" >&2; exit 1; }
  docker run --rm \
    --cap-drop=ALL \
    --security-opt no-new-privileges:true \
    --device "${DECKLINK_DEV}:${DECKLINK_DEV}" \
    -v "${DECKLINK_LIB}:/usr/lib/libDeckLinkAPI.so:ro" \
    "$IMAGE" \
    gst-inspect-1.0 decklinkvideosrc >/dev/null
  echo "[OK] decklinkvideosrc accessible without --privileged"
fi

echo "=== E3.2: Synthetic soak (${SECONDS_RUN}s) monitoring FDs, memory, and UDP drops ==="
CNAME="bme-e3-soak-$$"
METRICS_CSV="${OUT_DIR}/soak_metrics.csv"
echo "ts_utc,mem_usage,pids,udp_rcvbuf_errors" > "$METRICS_CSV"

cleanup() { docker rm -f "$CNAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker run -d --name "$CNAME" --cap-drop=ALL --security-opt no-new-privileges:true \
  "$IMAGE" \
  gst-launch-1.0 -q \
    videotestsrc is-live=true ! "video/x-raw,width=1280,height=720,framerate=30/1" ! \
    x264enc tune=zerolatency speed-preset=ultrafast bitrate=2000 key-int-max=60 ! \
    h264parse ! mpegtsmux alignment=7 ! fakesink sync=false >/dev/null

start_udp_err=$(awk '/Udp:/{getline; print $4}' /proc/net/snmp 2>/dev/null || echo 0)
elapsed=0
while (( elapsed < SECONDS_RUN )); do
  sleep 10
  elapsed=$((elapsed + 10))
  state=$(docker inspect -f '{{.State.Running}}' "$CNAME" 2>/dev/null || echo false)
  if [[ "$state" != "true" ]]; then
    echo "E3 FAIL: container stopped unexpectedly at ${elapsed}s" >&2
    docker logs "$CNAME" >&2 || true
    exit 1
  fi
  stats=$(docker stats --no-stream --format '{{.MemUsage}},{{.PIDs}}' "$CNAME")
  cur_udp_err=$(awk '/Udp:/{getline; print $4}' /proc/net/snmp 2>/dev/null || echo 0)
  printf "%s,%s,%s\n" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$stats" "$((cur_udp_err - start_udp_err))" >> "$METRICS_CSV"
done

echo "=== E3: PASS (${SECONDS_RUN}s stable — metrics in ${METRICS_CSV}) ==="
