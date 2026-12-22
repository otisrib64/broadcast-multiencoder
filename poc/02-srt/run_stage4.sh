#!/usr/bin/env bash
set -u
set -o pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
IMAGE="broadcast-multiencoder:dev"
DURATION=12
FORMAT=p
AAC_DELAY_SAMPLES=1024
PORT=9000
RUN_ID="$$"
NETWORK="stage4_${RUN_ID}"
ENGINE_CONTAINER="stage4_engine_${RUN_ID}"
SENDER_CONTAINER="stage4_sender_${RUN_ID}"
USER_SPEC="$(id -u):$(id -g)"

STATUS_SENDER=1
STATUS_ENGINE=1
STATUS_CHANNELS=1
STATUS_SYNC=1
STATUS_VIDEO=1
VIDEO_INFO=""
SYNC_OFFSET="unavailable"
SYNC_PERIOD="unavailable"

show_usage() {
  cat <<'EOF'
Usage: run_stage4.sh [--duration SECONDS] [--format p|i]
                     [--compensate-aac-delay-samples SAMPLES]

  p  1080p59.94
  i  1080i59.94 top-field-first
  SAMPLES defaults to 1024 (avenc_aac priming); 0 disables compensation
EOF
}

require_value() {
  if [[ -z "${2:-}" ]]; then
    echo "error: $1 requires a value" >&2
    show_usage >&2
    exit 2
  fi
}

parse_args() {
  while (($# > 0)); do
    case "$1" in
      --duration)
        require_value "$1" "${2:-}"
        DURATION="$2"
        shift 2
        ;;
      --format)
        require_value "$1" "${2:-}"
        FORMAT="$2"
        shift 2
        ;;
      --compensate-aac-delay-samples)
        require_value "$1" "${2:-}"
        AAC_DELAY_SAMPLES="$2"
        shift 2
        ;;
      -h|--help)
        show_usage
        exit 0
        ;;
      *)
        echo "error: unknown argument: $1" >&2
        show_usage >&2
        exit 2
        ;;
    esac
  done
  if [[ "$FORMAT" != p && "$FORMAT" != i ]]; then
    echo "error: --format accepts only p or i" >&2
    exit 2
  fi
  if [[ ! "$AAC_DELAY_SAMPLES" =~ ^[0-9]+$ ]]; then
    echo "error: --compensate-aac-delay-samples requires a non-negative integer" >&2
    exit 2
  fi
}

cleanup() {
  docker rm -f "$SENDER_CONTAINER" "$ENGINE_CONTAINER" >/dev/null 2>&1 || true
  docker network rm "$NETWORK" >/dev/null 2>&1 || true
}

docker_app() {
  docker run --rm \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" "$@"
}

generate_expected() {
  local expected="$PROJECT_ROOT/out/expected_ts.json"
  if [[ -f "$expected" ]]; then
    return 0
  fi
  echo "Generating out/expected_ts.json from single source channels.py..."
  docker_app python3 poc/01-synthetic/channels.py \
    --generate ts --output out/expected_ts.json
}

start_engine() {
  docker run -d \
    --name "$ENGINE_CONTAINER" \
    --network "$NETWORK" \
    --network-alias engine \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" \
    python3 poc/02-srt/engine_poc.py \
      --port "$PORT" \
      --format "$FORMAT" \
      --compensate-aac-delay-samples "$AAC_DELAY_SAMPLES" \
      --idle-shutdown-ms 3000 >/dev/null
}

run_sender() {
  docker run --rm \
    --name "$SENDER_CONTAINER" \
    --network "$NETWORK" \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" \
    python3 poc/02-srt/sender.py \
      --destination "engine:$PORT" \
      --duration "$DURATION" \
      --format "$FORMAT" \
      --compensate-aac-delay-samples "$AAC_DELAY_SAMPLES"
}

wait_engine() {
  local code
  code="$(docker wait "$ENGINE_CONTAINER")"
  docker logs "$ENGINE_CONTAINER"
  if [[ "$code" =~ ^[0-9]+$ ]]; then
    STATUS_ENGINE="$code"
  else
    echo "error: docker wait returned invalid exit code: $code" >&2
    STATUS_ENGINE=125
  fi
}

run_checks() {
  local file="out/stage4_${FORMAT}.ts"
  local sync_info
  docker_app python3 poc/tools/analyze_channels.py \
    "$file" out/expected_ts.json \
    --json "out/analysis_stage4_${FORMAT}.json"
  STATUS_CHANNELS=$?

  sync_info="$(docker_app python3 poc/tools/measure_sync.py \
    "$file" --json "out/sync_stage4_${FORMAT}.json")"
  STATUS_SYNC=$?
  printf '%s\n' "$sync_info"
  extract_sync_summary "$sync_info"

  VIDEO_INFO="$(docker_app ffprobe -v error -select_streams v:0 \
    -show_entries stream=codec_name,width,height,r_frame_rate,avg_frame_rate,field_order,color_range,color_space,color_transfer,color_primaries \
    -of default=noprint_wrappers=1 "$file")"
  if (($? != 0)); then
    STATUS_VIDEO=2
    return
  fi
  printf '\nVideo ffprobe:\n%s\n' "$VIDEO_INFO"
  verify_video
}

extract_sync_summary() {
  local sync_info="$1"
  local value
  value="$(printf '%s\n' "$sync_info" | sed -n 's/^Audio-video offset: //p')"
  [[ -z "$value" ]] || SYNC_OFFSET="$value"
  value="$(printf '%s\n' "$sync_info" | sed -n 's/^Frame period: //p')"
  [[ -z "$value" ]] || SYNC_PERIOD="$value"
}

verify_video() {
  local expected_rate expected_field
  if [[ "$FORMAT" == p ]]; then
    expected_rate="60000/1001"
    expected_field="progressive"
  else
    expected_rate="30000/1001"
    expected_field="tt"
  fi
  STATUS_VIDEO=0
  # ffprobe r_frame_rate is heuristic (turns into 60/1 with 1 tick of jitter); true
  # cadence is verified via VUI timing and PTS deltas.
  docker_app python3 poc/tools/verify_cadence.py "out/stage4_${FORMAT}.ts" "$expected_rate" || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"avg_frame_rate=$expected_rate"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"field_order=$expected_field"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_range=tv"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_space=bt709"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_transfer=bt709"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_primaries=bt709"* ]] || STATUS_VIDEO=1
}

status_label() {
  if (($1 == 0)); then
    printf 'OK'
  else
    printf 'FAIL (%s)' "$1"
  fi
}

show_summary() {
  printf '\nStage 4 summary (%s, %ss)\n' "$FORMAT" "$DURATION"
  printf '  SRT sender:         %s\n' "$(status_label "$STATUS_SENDER")"
  printf '  Engine/mux/EOS:     %s\n' "$(status_label "$STATUS_ENGINE")"
  printf '  16-ch identity:     %s\n' "$(status_label "$STATUS_CHANNELS")"
  printf '  A/V sync:           %s\n' "$(status_label "$STATUS_SYNC")"
  printf '    Measured offset:  %s\n' "$SYNC_OFFSET"
  printf '    Measured period:  %s\n' "$SYNC_PERIOD"
  printf '  Video/color/cadence:%s\n' " $(status_label "$STATUS_VIDEO")"
}

final_result() {
  local code
  for code in \
    "$STATUS_SENDER" "$STATUS_ENGINE" "$STATUS_CHANNELS" "$STATUS_SYNC" "$STATUS_VIDEO"; do
    if ((code != 0)); then
      return 1
    fi
  done
  return 0
}

main() {
  parse_args "$@"
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  mkdir -p "$PROJECT_ROOT/out"
  rm -f "$PROJECT_ROOT/out/stage4_${FORMAT}.ts"
  generate_expected || exit 2
  docker network create "$NETWORK" >/dev/null || exit 2
  start_engine || exit 2
  sleep 1

  run_sender
  STATUS_SENDER=$?
  wait_engine
  run_checks
  show_summary
  final_result
}

main "$@"
