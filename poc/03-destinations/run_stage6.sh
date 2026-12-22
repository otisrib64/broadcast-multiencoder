#!/usr/bin/env bash
# Stage 6: isolated destinations. Mid-stream, dest_b's server drops, recovers, and
# then freezes; dest_a (RTMP) and dest_c (SRT) must lose nothing while dest_b
# reconnects automatically starting on a keyframe.
# Usage: run_stage6.sh [--format p|i] [--duration S]
set -euo pipefail

OUTPUT_DIR="out/stage6"
DURATION=30
# shellcheck source=run_stage5.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/run_stage5.sh"

MTX_B="mediamtx_b_$SUFFIX"
DROP_S=6        # dest_b drops at t=6 s
RECOVER_S=14    # recovers at t=14 s
FREEZE_S=20     # freezes (docker pause) at t=20 s...
UNFREEZE_S=24   # ...until t=24 s

cleanup() {
  docker rm -f "$ENGINE" "$MTX" "$MTX_B" >/dev/null 2>&1 || true
  docker network rm "$NETWORK" >/dev/null 2>&1 || true
}

start_mediamtx_b() {
  docker run -d --name "$MTX_B" --network "$NETWORK" --network-alias mediamtx_b --user "$USER_SPEC" \
    -v "$PROJECT_ROOT/$OUTPUT_DIR/recordings:/recordings" \
    -e MTX_PATHDEFAULTS_RECORD=yes \
    -e MTX_PATHDEFAULTS_RECORDFORMAT=mpegts \
    -e MTX_PATHDEFAULTS_RECORDPATH=/recordings/%path/%Y-%m-%d_%H-%M-%S-%f \
    "$MEDIAMTX_IMAGE" >/dev/null
}

start_engine() {
  docker run -d --name "$ENGINE" --network "$NETWORK" --network-alias engine --user "$USER_SPEC" \
    -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" \
    python3 poc/03-destinations/multidestination.py --port 9000 --format "$FORMAT" \
      --destination "dest_a=rtmp://mediamtx:1935/live/dest_a" \
      --destination "dest_b=rtmp://mediamtx_b:1935/live/dest_b" \
      --destination "dest_c=srt://mediamtx:8890?streamid=publish:live/dest_c&mode=caller" >/dev/null
  sleep 2
}

inject_faults() {
  sleep "$DROP_S"; echo "t=${DROP_S}s: stopping dest_b server"; docker stop -t 0 "$MTX_B" >/dev/null
  sleep $((RECOVER_S - DROP_S)); echo "t=${RECOVER_S}s: starting dest_b server"; docker start "$MTX_B" >/dev/null
  sleep $((FREEZE_S - RECOVER_S)); echo "t=${FREEZE_S}s: freezing dest_b server"; docker pause "$MTX_B" >/dev/null
  sleep $((UNFREEZE_S - FREEZE_S)); echo "t=${UNFREEZE_S}s: unfreezing dest_b server"; docker unpause "$MTX_B" >/dev/null
}

wait_engine() {
  local code
  code="$(docker wait "$ENGINE")"
  docker logs "$ENGINE" >"$PROJECT_ROOT/$OUTPUT_DIR/engine.log" 2>&1
  sleep 2
  docker stop "$MTX" "$MTX_B" >/dev/null
  record_check "engine exited cleanly with EOS (no fatal error)" "$code"
}

count_frames() {
  docker_app ffprobe -v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets \
    -of csv=p=0 "$1" | grep -E '^[0-9]+$' | sed -n 1p
}

verify_continuity() {
  local dest="$1" file frames minimum
  file="$(recording_for "$dest")"
  [[ -n "$file" ]] || return 0
  frames="$(count_frames "$file")"
  # 1 s margin for connection startup and EOS.
  minimum=$(( (DURATION - 1) * $( [[ "$FORMAT" == p ]] && echo 60 || echo 30 ) * 1000 / 1001 ))
  echo "         recorded frames: $frames (minimum $minimum)"
  [[ "$frames" -ge "$minimum" ]]; record_check "$dest: no frame loss during dest_b fault" $?
}

verify_dest_b() {
  local files first_packet code
  files="$({ find "$PROJECT_ROOT/$OUTPUT_DIR/recordings/live/dest_b" -name '*.ts' -type f 2>/dev/null || true; } | wc -l | tr -d ' ')"
  echo "== dest_b: $files recording(s)"
  [[ "$files" -ge 2 ]]; record_check "dest_b: resumed streaming after drop (new recording)" $?
  grep -q '"state":"reconnecting"' "$PROJECT_ROOT/$OUTPUT_DIR/engine.log"; record_check "dest_b: entered reconnecting state" $?
  grep '"destination":"dest_b"' "$PROJECT_ROOT/$OUTPUT_DIR/engine.log" | grep '"destination_state"' \
    | sed 's/.*"state":"\([a-z]*\)","attempt":\([0-9]*\).*/         state=\1 attempt=\2/'
  first_packet="$(docker_app ffprobe -v error -select_streams v:0 -read_intervals '%+#1' \
    -show_entries packet=flags -of csv=p=0 "$(recording_for dest_b)" | sed -n 1p)"
  [[ "$first_packet" == K* ]]; record_check "dest_b: post-recovery recording starts on a keyframe" $?
  code=0; docker_app python3 poc/tools/analyze_channels.py "$(recording_for dest_b)" "$OUTPUT_DIR/expected_stereo.json" \
    >"$PROJECT_ROOT/$OUTPUT_DIR/channels_dest_b.txt" 2>&1 || code=$?
  record_check "dest_b: stereo identity after recovery" "$code"
  for dest in dest_a dest_c; do
    grep "\"destination_counters\",\"program\":\"multidestination\",\"destination\":\"$dest\"" "$PROJECT_ROOT/$OUTPUT_DIR/engine.log" \
      | grep -q '"failures":0'; record_check "$dest: zero failures recorded in engine" $?
  done
}

main() {
  trap cleanup EXIT
  prepare
  start_mediamtx
  start_mediamtx_b
  start_engine
  inject_faults &
  local injector=$!
  run_sender || record_check "sender" $?
  wait "$injector" || true
  wait_engine
  echo
  echo "Stage 6 summary ($FORMAT, ${DURATION}s):"
  for dest in dest_a dest_c; do
    verify_destination "$dest"
    verify_continuity "$dest"
  done
  DESTINATIONS="dest_a dest_c" verify_shared_encode
  verify_dest_b
  echo
  if ((FAILURES == 0)); then echo "STAGE 6: OK"; else echo "STAGE 6: $FAILURES failure(s)"; fi
  ((FAILURES == 0))
}

main
