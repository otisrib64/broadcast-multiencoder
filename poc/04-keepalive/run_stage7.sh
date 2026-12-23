#!/usr/bin/env bash
# Stage 7: Input keep-alive verification using GStreamer fallbackswitch.
# Simulates a multi-second primary input outage, asserts failover to black+silence,
# recovery back to primary, zero backward PTS jumps, and continuous output timestamps.
#
# Usage (inside QA container):
#   poc/04-keepalive/run_stage7.sh [--duration 12] [--drop-start 3] [--drop-end 8]
set -euo pipefail

DURATION=12
DROP_START=3
DROP_END=8
TIMEOUT_MS=500
MAX_GAP_MS=250
OUT_DIR="out/stage7"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --duration) DURATION="$2"; shift 2 ;;
    --drop-start) DROP_START="$2"; shift 2 ;;
    --drop-end) DROP_END="$2"; shift 2 ;;
    --timeout-ms) TIMEOUT_MS="$2"; shift 2 ;;
    --max-gap-ms) MAX_GAP_MS="$2"; shift 2 ;;
    --out-dir) OUT_DIR="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT_DIR"
TS_FILE="$OUT_DIR/keepalive.ts"
EVENTS_LOG="$OUT_DIR/events.jsonl"
rm -f "$TS_FILE" "$EVENTS_LOG"

echo "== Stage 7: Running keep-alive PoC (duration=${DURATION}s, outage=${DROP_START}s..${DROP_END}s, timeout=${TIMEOUT_MS}ms)"
python3 poc/04-keepalive/keepalive_poc.py \
  --output "$TS_FILE" \
  --duration "$DURATION" \
  --drop-start "$DROP_START" \
  --drop-end "$DROP_END" \
  --timeout-ms "$TIMEOUT_MS" \
  | tee "$EVENTS_LOG"

MIN_DURATION_S=$(python3 -c "print(max(1.0, float('${DURATION}') - 2.0))")

echo "== Stage 7: Verifying PTS continuity and failover/recovery transitions"
python3 poc/04-keepalive/pts_continuity.py \
  "$TS_FILE" \
  --max-gap-ms "$MAX_GAP_MS" \
  --min-duration-s "$MIN_DURATION_S" \
  --events-log "$EVENTS_LOG"

echo "STAGE 7: OK"
