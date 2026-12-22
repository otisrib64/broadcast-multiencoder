#!/usr/bin/env bash
# Stage 5: one encode shared across 3 destinations (2 RTMP + 1 SRT) on a local MediaMTX.
# Runs on the host (macOS bash 3.2 compatible). Usage: run_stage5.sh [--format p|i] [--duration S]
set -euo pipefail

PROJECT_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE="broadcast-multiencoder:dev"
MEDIAMTX_IMAGE="bluenviron/mediamtx:1"
# Overridable defaults: the Stage 6 runner reuses these functions via `source`.
FORMAT="${FORMAT:-p}"
DURATION="${DURATION:-12}"
SUFFIX="$$"
NETWORK="stage5_$SUFFIX"
MTX="mediamtx_$SUFFIX"
ENGINE="engine5_$SUFFIX"
OUTPUT_DIR="${OUTPUT_DIR:-out/stage5}"
DESTINATIONS="dest_a dest_b dest_c"
USER_SPEC="$(id -u):$(id -g)"
FAILURES=0

while (($# > 0)); do
  case "$1" in
    --format) FORMAT="$2"; shift 2 ;;
    --duration) DURATION="$2"; shift 2 ;;
    *) echo "error: unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$FORMAT" in p) RATE="60000/1001" ;; i) RATE="30000/1001" ;; *) echo "error: format must be p or i" >&2; exit 2 ;; esac

cleanup() {
  docker rm -f "$ENGINE" "$MTX" >/dev/null 2>&1 || true
  docker network rm "$NETWORK" >/dev/null 2>&1 || true
}

docker_app() {
  docker run --rm --user "$USER_SPEC" -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" "$@"
}

record_check() {
  local name="$1" code="$2"
  if [[ "$code" == 0 ]]; then echo "  OK     $name"; else echo "  FAIL   $name ($code)"; FAILURES=$((FAILURES + 1)); fi
}

prepare() {
  rm -rf "$PROJECT_ROOT/$OUTPUT_DIR"
  mkdir -p "$PROJECT_ROOT/$OUTPUT_DIR/recordings"
  docker network create "$NETWORK" >/dev/null
  docker_app python3 -c '
import json, sys
sys.path.insert(0, "poc/01-synthetic")
from channels import CHANNEL_FREQUENCIES_HZ as f
channels = [{"name": str(i + 1), "contributions": [{"freq_hz": f[i], "gain_db": -20.0}]} for i in range(2)]
json.dump({"tracks": [{"index": 0, "channels": channels}]}, open(sys.argv[1], "w"), indent=2)' "$OUTPUT_DIR/expected_stereo.json"
}

start_mediamtx() {
  # Record each received path to MPEG-TS so we can analyze exactly what the destination received.
  docker run -d --name "$MTX" --network "$NETWORK" --network-alias mediamtx --user "$USER_SPEC" \
    -v "$PROJECT_ROOT/$OUTPUT_DIR/recordings:/recordings" \
    -e MTX_PATHDEFAULTS_RECORD=yes \
    -e MTX_PATHDEFAULTS_RECORDFORMAT=mpegts \
    -e MTX_PATHDEFAULTS_RECORDPATH=/recordings/%path/%Y-%m-%d_%H-%M-%S-%f \
    "$MEDIAMTX_IMAGE" >/dev/null
  sleep 2
}

start_engine() {
  docker run -d --name "$ENGINE" --network "$NETWORK" --network-alias engine --user "$USER_SPEC" \
    -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" \
    python3 poc/03-destinations/multidestination.py --port 9000 --format "$FORMAT" \
      --destination "dest_a=rtmp://mediamtx:1935/live/dest_a" \
      --destination "dest_b=rtmp://mediamtx:1935/live/dest_b" \
      --destination "dest_c=srt://mediamtx:8890?streamid=publish:live/dest_c&mode=caller" >/dev/null
  sleep 2
}

run_sender() {
  docker run --rm --network "$NETWORK" --user "$USER_SPEC" -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app \
    "$IMAGE" python3 poc/02-srt/sender.py --destination engine:9000 --duration "$DURATION" --format "$FORMAT" \
    >"$PROJECT_ROOT/$OUTPUT_DIR/sender.log" 2>&1
}

wait_engine() {
  local code
  code="$(docker wait "$ENGINE")"
  docker logs "$ENGINE" >"$PROJECT_ROOT/$OUTPUT_DIR/engine.log" 2>&1
  sleep 2
  docker stop "$MTX" >/dev/null  # flush and close recording files
  record_check "engine exited cleanly with EOS" "$code"
}

recording_for() {
  { find "$PROJECT_ROOT/$OUTPUT_DIR/recordings/live/$1" -name '*.ts' -type f 2>/dev/null || true; } \
    | sort | tail -1 | sed "s|$PROJECT_ROOT/||"
}

verify_destination() {
  local dest="$1" file code
  file="$(recording_for "$dest")"
  if [[ -z "$file" ]]; then record_check "$dest: recording exists" 2; return; fi
  echo "== $dest ($file)"
  code=0; docker_app python3 poc/tools/analyze_channels.py "$file" "$OUTPUT_DIR/expected_stereo.json" \
    >"$PROJECT_ROOT/$OUTPUT_DIR/channels_$dest.txt" 2>&1 || code=$?
  record_check "$dest: stereo identity (channels 1-2)" "$code"
  code=0; docker_app python3 poc/tools/measure_sync.py "$file" \
    >"$PROJECT_ROOT/$OUTPUT_DIR/sync_$dest.txt" 2>&1 || code=$?
  grep -E '^Audio-video offset' "$PROJECT_ROOT/$OUTPUT_DIR/sync_$dest.txt" | sed 's/^/         /' || true
  record_check "$dest: A/V sync < 1 frame" "$code"
  # FLV (RTMP) stores timestamps in integer ms: add 1 ms quantization slack to tolerance.
  local tolerance=1
  [[ "$dest" == dest_c ]] || tolerance=2
  code=0; docker_app python3 poc/tools/verify_cadence.py "$file" "$RATE" --tolerance-ms "$tolerance" || code=$?
  record_check "$dest: cadence" "$code"
}

verify_shared_encode() {
  local args="" dest file code
  for dest in $DESTINATIONS; do
    file="$(recording_for "$dest")"
    [[ -n "$file" ]] && args="$args $file"
  done
  code=0
  # shellcheck disable=SC2086
  docker_app python3 poc/03-destinations/compare_video.py $args || code=$?
  record_check "identical video bitstream across all destinations (single encode)" "$code"
  grep -c '"operation":"destination_configured"' "$PROJECT_ROOT/$OUTPUT_DIR/engine.log" | sed 's/^/  destinations configured in engine: /'
}

main() {
  trap cleanup EXIT
  prepare
  start_mediamtx
  start_engine
  run_sender || record_check "sender" $?
  wait_engine
  echo
  echo "Stage 5 summary ($FORMAT, ${DURATION}s):"
  for dest in $DESTINATIONS; do verify_destination "$dest"; done
  verify_shared_encode
  echo
  if ((FAILURES == 0)); then echo "STAGE 5: OK"; else echo "STAGE 5: $FAILURES failure(s)"; fi
  ((FAILURES == 0))
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main
fi
