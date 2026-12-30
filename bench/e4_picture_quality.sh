#!/usr/bin/env bash
# Experiment E4: picture quality of NVENC settings at the same bitrate, scored with VMAF and XPSNR.
# VMAF (Video Multimethod Assessment Fusion, 0..100) estimates perceived quality; XPSNR (dB)
# measures luma signal-to-noise ratio. Both are higher-is-better.
# The reference is FFmpeg's h264_nvenc with OBS defaults (two-pass quarter resolution, spatial AQ, 2 B-frames).
#
# Usage: e4_picture_quality.sh CLIP.y4m...
#   BITRATE_KBPS=6000  FFMPEG=ffmpeg (needs libvmaf and h264_nvenc)  OUT_DIR=out/bench_e4
#
# Run it with no engine on air: encoding runs as fast as the GPU allows.
# Blind spots: compares against FFmpeg h264_nvenc (not real OBS), scores luma only for XPSNR,
# rewrites PTS to frame index N (cannot detect drops/duplicates or rate-control timing), and muxes MKV.
set -euo pipefail

# CBR target bitrate (kbps) and VBV buffer size; GOP (Group of Pictures) is 2 s at 60 fps.
BITRATE_KBPS="${BITRATE_KBPS:-6000}"
FFMPEG="${FFMPEG:-ffmpeg}"
OUT_DIR="${OUT_DIR:-out/bench_e4}"
GOP_FRAMES=120

[[ $# -gt 0 ]] || { echo "Usage: $0 CLIP.y4m..." >&2; exit 2; }
for tool in gst-launch-1.0 python3 "$FFMPEG"; do
  command -v "$tool" >/dev/null || { echo "ERROR: $tool not found" >&2; exit 1; }
done
"$FFMPEG" -v quiet -filters | grep -q libvmaf || { echo "ERROR: $FFMPEG has no libvmaf" >&2; exit 1; }
mkdir -p "$OUT_DIR"

# NVENC option sets tested in GStreamer against the FFmpeg `obs-like` baseline.
# AQ = Adaptive Quantization (redistributes bits from flat areas to detailed/moving regions).
declare -A VARIANTS=(
  [plain]=""
  [multipass]="multi-pass=two-pass-quarter"
  [spatial-aq]="spatial-aq=true"
  [multipass+aq]="multi-pass=two-pass-quarter spatial-aq=true"
  [multipass+aq+temporal]="multi-pass=two-pass-quarter spatial-aq=true temporal-aq=true"
  [multipass+aq+lookahead]="multi-pass=two-pass-quarter spatial-aq=true rc-lookahead=16"
)

encode_gstreamer() {
  local clip="$1" out="$2" options="$3"
  # shellcheck disable=SC2086  # options is a list of properties
  gst-launch-1.0 -q filesrc location="$clip" ! y4mdec ! videoconvert ! video/x-raw,format=NV12 ! \
    nvh264enc preset=p5 tune=high-quality rc-mode=cbr bitrate="$BITRATE_KBPS" vbv-buffer-size="$BITRATE_KBPS" \
      gop-size="$GOP_FRAMES" bframes=2 $options ! \
    video/x-h264,profile=high ! h264parse ! matroskamux ! filesink location="$out"
}

encode_obs_like() {
  local clip="$1" out="$2"
  "$FFMPEG" -v error -y -i "$clip" -pix_fmt nv12 -c:v h264_nvenc -preset p5 -tune hq -multipass qres -rc cbr \
    -b:v "${BITRATE_KBPS}k" -maxrate "${BITRATE_KBPS}k" -bufsize "${BITRATE_KBPS}k" -g "$GOP_FRAMES" -bf 2 \
    -spatial-aq 1 -profile:v high "$out"
}

score() {
  local clip="$1" encoded="$2" log="$3" xpsnr
  # Timestamps are rewritten so that both sides pair frame by frame.
  xpsnr=$("$FFMPEG" -hide_banner -nostats -i "$encoded" -i "$clip" -lavfi \
    "[0:v]settb=1/1000,setpts=N,format=yuv420p,split[a][c];[1:v]settb=1/1000,setpts=N,format=yuv420p,split[b][d];\
[a][b]libvmaf=n_threads=8:log_fmt=json:log_path=${log};[c][d]xpsnr" -f null - 2>&1 | sed -n 's/.*XPSNR *y: *\([0-9.]*\).*/\1/p')
  python3 - "$log" "$xpsnr" "$encoded" <<'P'
import json, os, sys
log, xpsnr, encoded = sys.argv[1:]
frames = [frame["metrics"]["vmaf"] for frame in json.load(open(log))["frames"]]
worst = sorted(frames)[:max(1, len(frames) // 100)]
print(f"VMAF {sum(frames) / len(frames):6.2f}  worst 1% {sum(worst) / len(worst):6.2f}  XPSNR {xpsnr}  "
      f"{len(frames)} frames  {os.path.getsize(encoded) / 1e6:.2f} MB")
P
}

for clip in "$@"; do
  name="$(basename "$clip" .y4m)"
  echo "== ${name} at ${BITRATE_KBPS} kbps"
  for variant in "${!VARIANTS[@]}" obs-like; do
    encoded="${OUT_DIR}/${name}_${variant}.mkv"
    if [[ "$variant" == obs-like ]]; then
      encode_obs_like "$clip" "$encoded"
    else
      encode_gstreamer "$clip" "$encoded" "${VARIANTS[$variant]}"
    fi
    printf '%-24s ' "$variant"
    score "$clip" "$encoded" "${encoded%.mkv}.json"
  done
done
