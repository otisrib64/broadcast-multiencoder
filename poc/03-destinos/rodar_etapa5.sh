#!/usr/bin/env bash
# Etapa 5: um encode compartilhado por 3 destinos (2 RTMP + 1 SRT) num MediaMTX local.
# Roda no host (bash 3.2 do macOS). Uso: rodar_etapa5.sh [--formato p|i] [--duracao S]
set -euo pipefail

PROJECT_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE="broadcast-multiencoder:dev"
MEDIAMTX_IMAGE="bluenviron/mediamtx:1"
# Valores sobrescrevíveis: o runner da etapa 6 reaproveita estas funções via `source`.
FORMATO="${FORMATO:-p}"
DURACAO="${DURACAO:-12}"
SUFIXO="$$"
REDE="etapa5_$SUFIXO"
MTX="mediamtx_$SUFIXO"
MOTOR="motor5_$SUFIXO"
SAIDA="${SAIDA:-out/etapa5}"
DESTINOS="dest_a dest_b dest_c"
USER_SPEC="$(id -u):$(id -g)"
FALHAS=0

while (($# > 0)); do
  case "$1" in
    --formato) FORMATO="$2"; shift 2 ;;
    --duracao) DURACAO="$2"; shift 2 ;;
    *) echo "erro: argumento desconhecido: $1" >&2; exit 2 ;;
  esac
done
case "$FORMATO" in p) TAXA="60000/1001" ;; i) TAXA="30000/1001" ;; *) echo "erro: formato p|i" >&2; exit 2 ;; esac

limpar() {
  docker rm -f "$MOTOR" "$MTX" >/dev/null 2>&1 || true
  docker network rm "$REDE" >/dev/null 2>&1 || true
}

docker_app() {
  docker run --rm --user "$USER_SPEC" -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" "$@"
}

registrar() {
  local nome="$1" codigo="$2"
  if [[ "$codigo" == 0 ]]; then echo "  OK     $nome"; else echo "  FALHA  $nome ($codigo)"; FALHAS=$((FALHAS + 1)); fi
}

preparar() {
  rm -rf "$PROJECT_ROOT/$SAIDA"
  mkdir -p "$PROJECT_ROOT/$SAIDA/gravacoes"
  docker network create "$REDE" >/dev/null
  docker_app python3 -c '
import json, sys
sys.path.insert(0, "poc/01-sintetica")
from canais import FREQUENCIAS_CANAIS_HZ as f
canais = [{"nome": str(i + 1), "contribuicoes": [{"freq_hz": f[i], "ganho_db": -20.0}]} for i in range(2)]
json.dump({"faixas": [{"indice": 0, "canais": canais}]}, open(sys.argv[1], "w"), indent=2)' "$SAIDA/expected_estereo.json"
}

subir_mediamtx() {
  # Grava cada caminho recebido em MPEG-TS, para analisar exatamente o que o destino recebeu.
  docker run -d --name "$MTX" --network "$REDE" --network-alias mediamtx --user "$USER_SPEC" \
    -v "$PROJECT_ROOT/$SAIDA/gravacoes:/gravacoes" \
    -e MTX_PATHDEFAULTS_RECORD=yes \
    -e MTX_PATHDEFAULTS_RECORDFORMAT=mpegts \
    -e MTX_PATHDEFAULTS_RECORDPATH=/gravacoes/%path/%Y-%m-%d_%H-%M-%S-%f \
    "$MEDIAMTX_IMAGE" >/dev/null
  sleep 2
}

subir_motor() {
  docker run -d --name "$MOTOR" --network "$REDE" --network-alias motor --user "$USER_SPEC" \
    -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" \
    python3 poc/03-destinos/multidestino.py --porta 9000 --formato "$FORMATO" \
      --destino "dest_a=rtmp://mediamtx:1935/live/dest_a" \
      --destino "dest_b=rtmp://mediamtx:1935/live/dest_b" \
      --destino "dest_c=srt://mediamtx:8890?streamid=publish:live/dest_c&mode=caller" >/dev/null
  sleep 2
}

rodar_emissor() {
  docker run --rm --network "$REDE" --user "$USER_SPEC" -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app \
    "$IMAGE" python3 poc/02-srt/emissor.py --destino motor:9000 --duracao "$DURACAO" --formato "$FORMATO" \
    >"$PROJECT_ROOT/$SAIDA/emissor.log" 2>&1
}

esperar_motor() {
  local codigo
  codigo="$(docker wait "$MOTOR")"
  docker logs "$MOTOR" >"$PROJECT_ROOT/$SAIDA/motor.log" 2>&1
  sleep 2
  docker stop "$MTX" >/dev/null  # fecha os arquivos de gravação
  registrar "motor encerrou com EOS" "$codigo"
}

gravacao_de() {
  { find "$PROJECT_ROOT/$SAIDA/gravacoes/live/$1" -name '*.ts' -type f 2>/dev/null || true; } \
    | sort | tail -1 | sed "s|$PROJECT_ROOT/||"
}

verificar_destino() {
  local destino="$1" arquivo codigo
  arquivo="$(gravacao_de "$destino")"
  if [[ -z "$arquivo" ]]; then registrar "$destino: gravação existe" 2; return; fi
  echo "== $destino ($arquivo)"
  codigo=0; docker_app python3 poc/tools/analisar_canais.py "$arquivo" "$SAIDA/expected_estereo.json" \
    >"$PROJECT_ROOT/$SAIDA/canais_$destino.txt" 2>&1 || codigo=$?
  registrar "$destino: identidade do estéreo (canais 1–2)" "$codigo"
  codigo=0; docker_app python3 poc/tools/medir_sync.py "$arquivo" \
    >"$PROJECT_ROOT/$SAIDA/sync_$destino.txt" 2>&1 || codigo=$?
  grep -E '^Offset' "$PROJECT_ROOT/$SAIDA/sync_$destino.txt" | sed 's/^/         /' || true
  registrar "$destino: sync A/V < 1 frame" "$codigo"
  # FLV (RTMP) grava timestamps em ms inteiros: soma-se 1 ms de quantização à tolerância.
  local tolerancia=1
  [[ "$destino" == dest_c ]] || tolerancia=2
  codigo=0; docker_app python3 poc/tools/verificar_cadencia.py "$arquivo" "$TAXA" --tolerancia-ms "$tolerancia" || codigo=$?
  registrar "$destino: cadência" "$codigo"
}

verificar_encode_compartilhado() {
  local args="" destino arquivo codigo
  for destino in $DESTINOS; do
    arquivo="$(gravacao_de "$destino")"
    [[ -n "$arquivo" ]] && args="$args $arquivo"
  done
  codigo=0
  # shellcheck disable=SC2086
  docker_app python3 poc/03-destinos/comparar_video.py $args || codigo=$?
  registrar "mesmo bitstream de vídeo em todos os destinos (um encode)" "$codigo"
  grep -c '"operation":"destination_configured"' "$PROJECT_ROOT/$SAIDA/motor.log" | sed 's/^/  destinos configurados no motor: /'
}

main() {
  trap limpar EXIT
  preparar
  subir_mediamtx
  subir_motor
  rodar_emissor || registrar "emissor" $?
  esperar_motor
  echo
  echo "Resumo da etapa 5 ($FORMATO, ${DURACAO}s):"
  for destino in $DESTINOS; do verificar_destino "$destino"; done
  verificar_encode_compartilhado
  echo
  if ((FALHAS == 0)); then echo "ETAPA 5: OK"; else echo "ETAPA 5: $FALHAS falha(s)"; fi
  ((FALHAS == 0))
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main
fi
