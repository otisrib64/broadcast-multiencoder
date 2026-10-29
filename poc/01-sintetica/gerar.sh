#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
OUTPUT_DIR="$PROJECT_ROOT/out"

DURACAO=10
FORMATO=p
AUDIO_SAMPLES_PER_BUFFER=480
VIDEO_ENCODER=()

mostrar_uso() {
  cat <<'EOF'
Uso: gerar.sh [--duracao SEGUNDOS] [--formato p|i]

  p  1080p59,94
  i  1080i59,94 (29,97 quadros/s, top-field-first)
EOF
}

exigir_valor() {
  local opcao="$1"
  local valor="${2:-}"

  if [[ -z "$valor" ]]; then
    echo "erro: $opcao exige um valor" >&2
    mostrar_uso >&2
    exit 2
  fi
}

ler_argumentos() {
  while (($# > 0)); do
    case "$1" in
      --duracao)
        exigir_valor "$1" "${2:-}"
        DURACAO="$2"
        shift 2
        ;;
      --formato)
        exigir_valor "$1" "${2:-}"
        FORMATO="$2"
        shift 2
        ;;
      -h|--help)
        mostrar_uso
        exit 0
        ;;
      *)
        echo "erro: argumento desconhecido: $1" >&2
        mostrar_uso >&2
        exit 2
        ;;
    esac
  done

  if [[ "$FORMATO" != p && "$FORMATO" != i ]]; then
    echo "erro: --formato aceita apenas p ou i" >&2
    exit 2
  fi
}

calcular_buffers() {
  python3 - "$DURACAO" <<'PY'
import math
import sys

try:
    duracao = float(sys.argv[1])
except ValueError as error:
    raise SystemExit("erro: --duracao deve ser um número") from error

if not math.isfinite(duracao) or duracao <= 0:
    raise SystemExit("erro: --duracao deve ser maior que zero")

quadros_entrada = math.ceil(duracao * 60_000 / 1_001)
duracao_real = quadros_entrada * 1_001 / 60_000
buffers_audio = math.ceil(duracao_real * 100)
print(quadros_entrada, buffers_audio)
PY
}

configurar_video_encoder() {
  # Este é o único ponto que precisa mudar quando o perfil NVENC for introduzido.
  VIDEO_ENCODER=(
    x264enc
    tune=zerolatency
    speed-preset=veryfast
    bitrate=8000
    key-int-max=60
  )
  if [[ "$FORMATO" == i ]]; then
    VIDEO_ENCODER+=(interlaced=true)
  fi
}

adicionar_video() {
  local -n pipeline_ref="$1"
  local caps_progressivo="video/x-raw,format=I420,width=1920,height=1080,framerate=60000/1001,colorimetry=bt709,interlace-mode=progressive"
  local caps_entrelacado="video/x-raw,format=I420,width=1920,height=1080,framerate=30000/1001,colorimetry=bt709,interlace-mode=interleaved,field-order=top-field-first"
  pipeline_ref+=(
    videotestsrc pattern=smpte is-live=false "num-buffers=$VIDEO_BUFFERS"
    ! "$caps_progressivo"
    ! timeoverlay "font-desc=Sans 24"
  )

  if [[ "$FORMATO" == i ]]; then
    pipeline_ref+=(
      ! interlace field-pattern=1:1 top-field-first=true
      ! "$caps_entrelacado"
    )
  fi

  pipeline_ref+=(! "${VIDEO_ENCODER[@]}")
}

adicionar_fontes_audio() {
  local -n pipeline_ref="$1"
  local destino="$2"
  local indice=0
  local identidade frequencia volume
  local caps_mono="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=1,channel-mask=(bitmask)0x0000000000000000"

  for identidade in "${IDENTIDADES_CANAIS[@]}"; do
    read -r frequencia volume <<<"$identidade"
    pipeline_ref+=(
      audiotestsrc wave=sine is-live=false
      "freq=$frequencia" "volume=$volume"
      "samplesperbuffer=$AUDIO_SAMPLES_PER_BUFFER"
      "num-buffers=$AUDIO_BUFFERS"
      ! "$caps_mono"
      ! queue
      ! "$destino.sink_$indice"
    )
    ((indice += 1))
  done
}

imprimir_pipeline() {
  local argumento
  printf '\nPipeline GStreamer:\n '
  for argumento in "$@"; do
    printf ' %q' "$argumento"
  done
  printf '\n\n'
}

executar_pipeline() {
  imprimir_pipeline "$@"
  if ! "$@"; then
    echo "erro: gst-launch-1.0 terminou com falha" >&2
    return 1
  fi
}

gerar_referencia() {
  local caps_16ch="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local caps_pcm="audio/x-raw,format=S24LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local pipeline=(gst-launch-1.0 -e -v)

  pipeline+=(matroskamux name=ref_mux ! filesink "location=$OUTPUT_DIR/ref_16ch_${FORMATO}.mkv")
  adicionar_video pipeline
  pipeline+=(
    ! h264parse
    ! queue
    ! ref_mux.
    interleave name=audio_16ch channel-positions-from-input=false
    ! "$caps_16ch"
    ! audioconvert
    ! "$caps_pcm"
    ! queue
    ! ref_mux.
  )
  adicionar_fontes_audio pipeline audio_16ch
  executar_pipeline "${pipeline[@]}"
}

matriz_selecao_par() {
  # Matriz 2x16 explícita: saída L = canal 2k+1, R = canal 2k+2, ganho 1,0, nada mais.
  local canal_esquerdo="$1"
  local canal_direito="$2"
  local linhas=() saida canal valor linha
  for saida in "$canal_esquerdo" "$canal_direito"; do
    linha=()
    for canal in {0..15}; do
      valor="(float)0.0"
      if ((canal == saida)); then valor="(float)1.0"; fi
      linha+=("$valor")
    done
    linhas+=("<$(IFS=,; echo "${linha[*]}")>")
  done
  echo "<$(IFS=,; echo "${linhas[*]}")>"
}

adicionar_par_aac() {
  local -n pipeline_ref="$1"
  local par="$2"
  local canal_esquerdo=$((par * 2))
  local canal_direito=$((canal_esquerdo + 1))
  local pid=$((257 + par))
  local caps_estereo="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,channel-mask=(bitmask)0x0000000000000003"

  pipeline_ref+=(
    audio_tee.
    ! queue
    # audiomixmatrix seria o elemento natural, mas o parser do gst-launch não converte
    # matriz aninhada para GValueArray; audioconvert mix-matrix aceita GstValueArray.
    ! audioconvert "mix-matrix=$(matriz_selecao_par "$canal_esquerdo" "$canal_direito")"
    ! "$caps_estereo"
    ! avenc_aac bitrate=192000
    ! aacparse
    ! queue
    ! "ts_mux.sink_$pid"
  )
}

gerar_transporte() {
  local caps_16ch="audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,channel-mask=(bitmask)0x0000000000000000"
  local caps_h264_ts="video/x-h264,stream-format=byte-stream,alignment=au"
  local pipeline=(gst-launch-1.0 -e -v)
  local par

  pipeline+=(mpegtsmux name=ts_mux alignment=7 ! filesink "location=$OUTPUT_DIR/ts_8x2_${FORMATO}.ts")
  adicionar_video pipeline
  pipeline+=(
    ! h264parse config-interval=-1
    ! "$caps_h264_ts"
    ! queue
    ! ts_mux.sink_256
    interleave name=audio_16ch channel-positions-from-input=false
    ! "$caps_16ch"
    ! tee name=audio_tee
  )
  adicionar_fontes_audio pipeline audio_16ch

  for par in {0..7}; do
    adicionar_par_aac pipeline "$par"
  done

  executar_pipeline "${pipeline[@]}"
}

main() {
  ler_argumentos "$@"
  configurar_video_encoder
  read -r VIDEO_BUFFERS AUDIO_BUFFERS < <(calcular_buffers)
  mapfile -t IDENTIDADES_CANAIS < <(python3 "$SCRIPT_DIR/canais.py" --listar-gst)

  if ((${#IDENTIDADES_CANAIS[@]} != 16)); then
    echo "erro: canais.py não retornou as 16 identidades de canal" >&2
    exit 2
  fi

  mkdir -p "$OUTPUT_DIR"
  python3 "$SCRIPT_DIR/canais.py" --gerar ref --saida "$OUTPUT_DIR/expected_ref.json"
  python3 "$SCRIPT_DIR/canais.py" --gerar ts --saida "$OUTPUT_DIR/expected_ts.json"

  gerar_referencia
  gerar_transporte
}

main "$@"
