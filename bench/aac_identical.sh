#!/usr/bin/env bash
# Proves that the patched AAC encoder gives the same bytes as the one of Ubuntu's FFmpeg, and shows
# how much CPU each takes. Builds both in a container, with the source and flags of Dockerfile.engine.
# Usage: bench/aac_identical.sh [SOUND.f32 ...]   (more sounds: raw f32le, stereo, 48 kHz)
# Needs Docker and ffmpeg. The first run downloads the source and takes some minutes.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${OUT:-$ROOT/target/aac-identical}"
mkdir -p "$OUT/sounds"

# Only the FFmpeg stage of the production image, before and after the patch.
docker build -q --target ffmpeg-source -t bme-ffmpeg-source -f "$ROOT/docker/Dockerfile.engine" "$ROOT" >/dev/null
docker run --rm -e "JOBS=${JOBS:-2}" -v "$ROOT/bench/aac_encode.c:/aac_encode.c:ro" -v "$OUT:/out" bme-ffmpeg-source bash -euc '
  build() {
    ./configure --disable-everything --disable-autodetect --disable-programs --disable-doc --enable-encoder=aac >/dev/null
    make -j"${JOBS:-2}" >/dev/null 2>&1
    gcc -O2 -I. /aac_encode.c -o "/out/$1" libavcodec/libavcodec.a libswresample/libswresample.a libavutil/libavutil.a -lm -lpthread
  }
  build patched
  make distclean >/dev/null 2>&1
  patch -Rsp1 < /src/aac-avx2.patch
  build original
  chmod 755 /out/original /out/patched'

sound() { # NAME LAVFI_GRAPH
  [[ -s "$OUT/sounds/$1.f32" ]] || ffmpeg -v error -f lavfi -i "$2" -t 15 -ar 48000 -ac 2 -f f32le "$OUT/sounds/$1.f32"
}
sound noise "anoisesrc=color=pink:amplitude=0.5:seed=1:r=48000[a];anoisesrc=color=pink:amplitude=0.5:seed=2:r=48000[b];[a][b]join=inputs=2:channel_layout=stereo"
sound mono "anoisesrc=color=white:amplitude=0.3:seed=3:r=48000,pan=stereo|c0=c0|c1=c0"
sound tones "aevalsrc=0.3*sin(2*PI*997*t)+0.1*sin(2*PI*7013*t)|0.3*sin(2*PI*440*t):s=48000"
sound sweep "aevalsrc=0.5*sin(2*PI*(20*t+666*t*t))|0.5*cos(2*PI*(20*t+666*t*t)):s=48000"
sound clicks "aevalsrc=0.9*(random(0)*2-1)*exp(-90*mod(t\,0.37))|0.7*(random(1)*2-1)*exp(-30*mod(t\,0.53)):s=48000"
sound clipped "anoisesrc=color=pink:amplitude=1:seed=4:r=48000,volume=12dB,aformat=sample_fmts=s16:channel_layouts=stereo"
sound gated "aevalsrc=0.4*sin(2*PI*600*t)*lt(mod(t\,2)\,1)|0.2*(random(0)*2-1)*gte(mod(t\,2)\,1):s=48000"
sound quiet "anoisesrc=color=pink:amplitude=0.0001:seed=5:r=48000,aformat=channel_layouts=stereo"
sound silence "anullsrc=r=48000:cl=stereo"

different=0
printf '%-12s %7s %10s %10s %6s\n' sound bit/s 'before us' 'after us' gain
for file in "$OUT"/sounds/*.f32 "$@"; do
  for rate in 128000 192000 256000; do
    read -r wanted before < <("$OUT/original" "$file" "$rate" 2>/dev/null)
    read -r got after < <("$OUT/patched" "$file" "$rate" 2>/dev/null)
    read -r plain _ < <("$OUT/patched" "$file" "$rate" 0 2>/dev/null)
    read -r reference _ < <("$OUT/original" "$file" "$rate" 0 2>/dev/null)
    verdict=""
    [[ -n "$wanted" && "$wanted" == "$got" ]] || { verdict="  DIFFERENT"; different=1; }
    [[ -n "$reference" && "$plain" == "$reference" ]] || { verdict+="  DIFFERENT WITHOUT AVX2"; different=1; }
    awk -v n="$(basename "$file" .f32)" -v r="$rate" -v b="$before" -v a="$after" -v v="$verdict" \
      'BEGIN { printf "%-12s %7d %10.1f %10.1f %5.2fx%s\n", n, r, b, a, b / a, v }'
  done
done

# What the encoder reads from memory it never wrote differs between processes, so one run proves
# nothing. Short windows in groups are where that shows: many processes for each of these sounds.
PROCESSES="${PROCESSES:-20}"
echo "sounds full of transients, $PROCESSES processes each"
for seed in 1 2 3 4; do
  for rate in 128000 192000 256000; do
    read -r wanted _ < <("$OUT/original" "bursts:$seed" "$rate" 2>/dev/null)
    read -r reference _ < <("$OUT/original" "bursts:$seed" "$rate" 0 2>/dev/null)
    crashed=0 wrong=0
    for ((i = 0; i < PROCESSES; i++)); do
      if result="$("$OUT/patched" "bursts:$seed" "$rate" 2>/dev/null)"; then
        [[ -n "$wanted" && "${result%% *}" == "$wanted" ]] || wrong=$((wrong + 1))
      else
        crashed=$((crashed + 1))
      fi
    done 2>/dev/null
    read -r plain _ < <("$OUT/patched" "bursts:$seed" "$rate" 0 2>/dev/null)
    [[ -n "$reference" && "$plain" == "$reference" ]] || wrong=$((wrong + 1))
    printf 'bursts:%-5s %7d  crashed %2d  different %2d\n' "$seed" "$rate" "$crashed" "$wrong"
    [[ "$crashed$wrong" == 00 ]] || different=1
  done
done
if [[ "$different" != 0 ]]; then
  echo "the encoders differ" >&2
  exit 1
fi
echo "same bytes in every case"
