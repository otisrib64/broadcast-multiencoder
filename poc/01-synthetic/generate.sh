#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
OUTPUT_DIR="$PROJECT_ROOT/out"

DURATION=10
FORMAT=p
AUDIO_SAMPLES_PER_BUFFER=480
VIDEO_ENCODER=()

show_usage() {
  cat <<'EOF'
Usage: generate.sh [--duration SECONDS] [--format p|i]

  p  1080p59.94
  i  1080i59.94 (29.97 frames/s, top-field-first)
EOF
}

require_value() {
  local option="$1"
  local value="${2:-}"

  if [[ -z "$value" ]]; then
    echo "error: $option requires a value" >&2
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
}

calculate_buffers() {
  python3 - "$DURATION" <<'PY'
import math
import sys

try:
    duration = float(sys.argv[1])
except ValueError as error:
    raise SystemExit("error: --duration must be a number") from error

if not math.isfinite(duration) or duration <= 0:
    raise SystemExit("error: --duration must be greater than zero")

input_frames = math.ceil(duration * 60_000 / 1_001)
actual_duration = input_frames * 1_001 / 60_000
audio_buffers = math.ceil(actual_duration * 100)
print(input_frames, audio_buffers)
PY
}

configure_video_encoder() {
  # This is the single place that needs to change when the NVENC profile is introduced.
  VIDEO_ENCODER=(
    x264enc
    tune=zerolatency
    speed-preset=veryfast
    bitrate=8000
    key-int-max=60
  )
  if [[ "$FORMAT" == i ]]; then
    VIDEO_ENCODER+=(interlaced=true)
  fi
}

add_video() {
  local -n pipeline_ref="$1"
  local progressive_caps="video/x-raw,format=I420,width=1920,height=1080,framerate=60000/1001,colorimetry=bt709,interlace-mode=progressive"
  local interlaced_caps="video/x-raw,format=I420,width=1920,height=1080,framerate=30000/1001,colorimetry=bt709,interlace-mode=interleaved,field-order=top-field-first"
  pipeline_ref+=(
    videotestsrc pattern=smpte is-live=false "num-buffers=$VIDEO_BUFFERS"
    ! "$progressive_caps"
    ! timeoverlay "font-desc=Sans 24"
  )

  if [[ "$FORMAT" == i ]]; then
    pipeline_ref+=(
      ! interlace field-pattern=1:1 top-field-first=true
      ! "$interlaced_caps"
    )
  fi

  pipeline_ref+=(! "${VIDEO_ENCODER[@]}")
}

add_audio_sources() {
  local -n pipeline_ref="$1"
  local target="$2"
  local index=0
  local identity frequency volume
  local mono_caps="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=1,channel-mask=(bitmask)0x0000000000000000"

  for identity in "${CHANNEL_IDENTITIES[@]}"; do
    read -r frequency volume <<<"$identity"
    pipeline_ref+=(
      audiotestsrc wave=sine is-live=false
      "freq=$frequency" "volume=$volume"
      "samplesperbuffer=$AUDIO_SAMPLES_PER_BUFFER"
      "num-buffers=$AUDIO_BUFFERS"
      ! "$mono_caps"
      ! queue
      ! "$target.sink_$index"
    )
    ((index += 1))
  done
}

print_pipeline() {
  local arg
  printf '\nGStreamer pipeline:\n '
  for arg in "$@"; do
    printf ' %q' "$arg"
  done
  printf '\n\n'
}

run_pipeline() {
  print_pipeline "$@"
  if ! "$@"; then
    echo "error: gst-launch-1.0 exited with failure" >&2
    return 1
  fi
}

generate_reference() {
  local caps_16ch="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local pcm_caps="audio/x-raw,format=S24LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local pipeline=(gst-launch-1.0 -e -v)

  pipeline+=(matroskamux name=ref_mux ! filesink "location=$OUTPUT_DIR/ref_16ch_${FORMAT}.mkv")
  add_video pipeline
  pipeline+=(
    ! h264parse
    ! queue
    ! ref_mux.
    interleave name=audio_16ch channel-positions-from-input=false
    ! "$caps_16ch"
    ! audioconvert
    ! "$pcm_caps"
    ! queue
    ! ref_mux.
  )
  add_audio_sources pipeline audio_16ch
  run_pipeline "${pipeline[@]}"
}

pair_selection_matrix() {
  # Explicit 2x16 matrix: output L = channel 2k+1, R = channel 2k+2, gain 1.0, nothing else.
  local left_channel="$1"
  local right_channel="$2"
  local rows=() output channel value row
  for output in "$left_channel" "$right_channel"; do
    row=()
    for channel in {0..15}; do
      value="(float)0.0"
      if ((channel == output)); then value="(float)1.0"; fi
      row+=("$value")
    done
    rows+=("<$(IFS=,; echo "${row[*]}")>")
  done
  echo "<$(IFS=,; echo "${rows[*]}")>"
}

add_aac_pair() {
  local -n pipeline_ref="$1"
  local pair="$2"
  local left_channel=$((pair * 2))
  local right_channel=$((left_channel + 1))
  local pid=$((257 + pair))
  local stereo_caps="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,channel-mask=(bitmask)0x0000000000000003"

  pipeline_ref+=(
    audio_tee.
    ! queue
    # audiomixmatrix would be the natural element, but the gst-launch parser does not convert
    # nested matrices to GValueArray; audioconvert mix-matrix accepts GstValueArray.
    ! audioconvert "mix-matrix=$(pair_selection_matrix "$left_channel" "$right_channel")"
    ! "$stereo_caps"
    ! avenc_aac bitrate=192000
    ! aacparse
    ! queue
    ! "ts_mux.sink_$pid"
  )
}

generate_transport() {
  local caps_16ch="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local h264_ts_caps="video/x-h264,stream-format=byte-stream,alignment=au"
  local pipeline=(gst-launch-1.0 -e -v)
  local pair

  pipeline+=(mpegtsmux name=ts_mux alignment=7 ! filesink "location=$OUTPUT_DIR/ts_8x2_${FORMAT}.ts")
  add_video pipeline
  pipeline+=(
    ! h264parse config-interval=-1
    ! "$h264_ts_caps"
    ! queue
    ! ts_mux.sink_256
    interleave name=audio_16ch channel-positions-from-input=false
    ! "$caps_16ch"
    ! tee name=audio_tee
  )
  add_audio_sources pipeline audio_16ch

  for pair in {0..7}; do
    add_aac_pair pipeline "$pair"
  done

  run_pipeline "${pipeline[@]}"
}

main() {
  parse_args "$@"
  configure_video_encoder
  read -r VIDEO_BUFFERS AUDIO_BUFFERS < <(calculate_buffers)
  mapfile -t CHANNEL_IDENTITIES < <(python3 "$SCRIPT_DIR/channels.py" --list-gst)

  if ((${#CHANNEL_IDENTITIES[@]} != 16)); then
    echo "error: channels.py did not return all 16 channel identities" >&2
    exit 2
  fi

  mkdir -p "$OUTPUT_DIR"
  python3 "$SCRIPT_DIR/channels.py" --generate ref --output "$OUTPUT_DIR/expected_ref.json"
  python3 "$SCRIPT_DIR/channels.py" --generate ts --output "$OUTPUT_DIR/expected_ts.json"

  generate_reference
  generate_transport
}

main "$@"
