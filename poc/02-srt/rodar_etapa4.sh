#!/usr/bin/env bash
set -u
set -o pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
IMAGE="broadcast-multiencoder:dev"
DURACAO=12
FORMATO=p
ATRASO_AAC_AMOSTRAS=1024
PORTA=9000
RUN_ID="$$"
REDE="etapa4_${RUN_ID}"
MOTOR_CONTAINER="etapa4_motor_${RUN_ID}"
EMISSOR_CONTAINER="etapa4_emissor_${RUN_ID}"
USER_SPEC="$(id -u):$(id -g)"

STATUS_EMISSOR=1
STATUS_MOTOR=1
STATUS_CANAIS=1
STATUS_SYNC=1
STATUS_VIDEO=1
VIDEO_INFO=""
SYNC_OFFSET="indisponível"
SYNC_PERIODO="indisponível"

mostrar_uso() {
  cat <<'EOF'
Uso: rodar_etapa4.sh [--duracao SEGUNDOS] [--formato p|i]
                       [--compensar-atraso-aac-amostras AMOSTRAS]

  p  1080p59,94
  i  1080i59,94 top-field-first
  AMOSTRAS usa 1024 por padrão (priming do avenc_aac); 0 desliga
EOF
}

exigir_valor() {
  if [[ -z "${2:-}" ]]; then
    echo "erro: $1 exige um valor" >&2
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
      --compensar-atraso-aac-amostras)
        exigir_valor "$1" "${2:-}"
        ATRASO_AAC_AMOSTRAS="$2"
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
  if [[ ! "$ATRASO_AAC_AMOSTRAS" =~ ^[0-9]+$ ]]; then
    echo "erro: --compensar-atraso-aac-amostras exige inteiro não negativo" >&2
    exit 2
  fi
}

limpar() {
  docker rm -f "$EMISSOR_CONTAINER" "$MOTOR_CONTAINER" >/dev/null 2>&1 || true
  docker network rm "$REDE" >/dev/null 2>&1 || true
}

docker_app() {
  docker run --rm \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" "$@"
}

gerar_expected() {
  local expected="$PROJECT_ROOT/out/expected_ts.json"
  if [[ -f "$expected" ]]; then
    return 0
  fi
  echo "Gerando out/expected_ts.json pela fonte única canais.py..."
  docker_app python3 poc/01-sintetica/canais.py \
    --gerar ts --saida out/expected_ts.json
}

subir_motor() {
  docker run -d \
    --name "$MOTOR_CONTAINER" \
    --network "$REDE" \
    --network-alias motor \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" \
    python3 poc/02-srt/motor_poc.py \
      --porta "$PORTA" \
      --formato "$FORMATO" \
      --compensar-atraso-aac-amostras "$ATRASO_AAC_AMOSTRAS" \
      --encerrar-sem-entrada-ms 3000 >/dev/null
}

rodar_emissor() {
  docker run --rm \
    --name "$EMISSOR_CONTAINER" \
    --network "$REDE" \
    --user "$USER_SPEC" \
    -e HOME=/tmp \
    -v "$PROJECT_ROOT:/app" \
    -w /app \
    "$IMAGE" \
    python3 poc/02-srt/emissor.py \
      --destino "motor:$PORTA" \
      --duracao "$DURACAO" \
      --formato "$FORMATO" \
      --compensar-atraso-aac-amostras "$ATRASO_AAC_AMOSTRAS"
}

esperar_motor() {
  local codigo
  codigo="$(docker wait "$MOTOR_CONTAINER")"
  docker logs "$MOTOR_CONTAINER"
  if [[ "$codigo" =~ ^[0-9]+$ ]]; then
    STATUS_MOTOR="$codigo"
  else
    echo "erro: docker wait retornou código inválido: $codigo" >&2
    STATUS_MOTOR=125
  fi
}

rodar_verificacoes() {
  local arquivo="out/etapa4_${FORMATO}.ts"
  local sync_info
  docker_app python3 poc/tools/analisar_canais.py \
    "$arquivo" out/expected_ts.json \
    --json "out/analise_etapa4_${FORMATO}.json"
  STATUS_CANAIS=$?

  sync_info="$(docker_app python3 poc/tools/medir_sync.py \
    "$arquivo" --json "out/sync_etapa4_${FORMATO}.json")"
  STATUS_SYNC=$?
  printf '%s\n' "$sync_info"
  extrair_resumo_sync "$sync_info"

  VIDEO_INFO="$(docker_app ffprobe -v error -select_streams v:0 \
    -show_entries stream=codec_name,width,height,r_frame_rate,avg_frame_rate,field_order,color_range,color_space,color_transfer,color_primaries \
    -of default=noprint_wrappers=1 "$arquivo")"
  if (($? != 0)); then
    STATUS_VIDEO=2
    return
  fi
  printf '\nffprobe de vídeo:\n%s\n' "$VIDEO_INFO"
  verificar_video
}

extrair_resumo_sync() {
  local sync_info="$1"
  local valor
  valor="$(printf '%s\n' "$sync_info" | sed -n 's/^Offset áudio-vídeo: //p')"
  [[ -z "$valor" ]] || SYNC_OFFSET="$valor"
  valor="$(printf '%s\n' "$sync_info" | sed -n 's/^Período de frame: //p')"
  [[ -z "$valor" ]] || SYNC_PERIODO="$valor"
}

verificar_video() {
  local taxa_esperada field_esperado
  if [[ "$FORMATO" == p ]]; then
    taxa_esperada="60000/1001"
    field_esperado="progressive"
  else
    taxa_esperada="30000/1001"
    field_esperado="tt"
  fi
  STATUS_VIDEO=0
  # r_frame_rate do ffprobe é heurística (vira 60/1 com 1 tick de jitter); a cadência
  # real é conferida pelo VUI e pelos PTS.
  docker_app python3 poc/tools/verificar_cadencia.py "out/etapa4_${FORMATO}.ts" "$taxa_esperada" || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"avg_frame_rate=$taxa_esperada"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"field_order=$field_esperado"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_range=tv"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_space=bt709"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_transfer=bt709"* ]] || STATUS_VIDEO=1
  [[ "$VIDEO_INFO" == *"color_primaries=bt709"* ]] || STATUS_VIDEO=1
}

rotulo_status() {
  if (($1 == 0)); then
    printf 'OK'
  else
    printf 'FALHA (%s)' "$1"
  fi
}

mostrar_resumo() {
  printf '\nResumo da Etapa 4 (%s, %ss)\n' "$FORMATO" "$DURACAO"
  printf '  Emissor SRT:       %s\n' "$(rotulo_status "$STATUS_EMISSOR")"
  printf '  Motor/mux/EOS:     %s\n' "$(rotulo_status "$STATUS_MOTOR")"
  printf '  Identidade 16 ch:  %s\n' "$(rotulo_status "$STATUS_CANAIS")"
  printf '  Sync A/V:          %s\n' "$(rotulo_status "$STATUS_SYNC")"
  printf '    Offset medido:   %s\n' "$SYNC_OFFSET"
  printf '    Período medido:  %s\n' "$SYNC_PERIODO"
  printf '  Vídeo/cor/cadência: %s\n' "$(rotulo_status "$STATUS_VIDEO")"
}

resultado_final() {
  local codigo
  for codigo in \
    "$STATUS_EMISSOR" "$STATUS_MOTOR" "$STATUS_CANAIS" "$STATUS_SYNC" "$STATUS_VIDEO"; do
    if ((codigo != 0)); then
      return 1
    fi
  done
  return 0
}

main() {
  ler_argumentos "$@"
  trap limpar EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  mkdir -p "$PROJECT_ROOT/out"
  rm -f "$PROJECT_ROOT/out/etapa4_${FORMATO}.ts"
  gerar_expected || exit 2
  docker network create "$REDE" >/dev/null || exit 2
  subir_motor || exit 2
  sleep 1

  rodar_emissor
  STATUS_EMISSOR=$?
  esperar_motor
  rodar_verificacoes
  mostrar_resumo
  resultado_final
}

main "$@"
