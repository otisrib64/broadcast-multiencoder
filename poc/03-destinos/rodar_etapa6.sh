#!/usr/bin/env bash
# Etapa 6: destinos isolados. Durante a transmissão, o servidor do dest_b cai, volta e
# depois congela; dest_a (RTMP) e dest_c (SRT) não podem perder nada e dest_b deve
# reconectar sozinho, recomeçando num keyframe.
# Uso: rodar_etapa6.sh [--formato p|i] [--duracao S]
set -euo pipefail

SAIDA="out/etapa6"
DURACAO=30
# shellcheck source=rodar_etapa5.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/rodar_etapa5.sh"

MTX_B="mediamtx_b_$SUFIXO"
QUEDA_S=6        # dest_b cai em t=6 s
RETORNO_S=14     # volta em t=14 s
CONGELA_S=20     # congela (docker pause) em t=20 s…
DESCONGELA_S=24  # …até t=24 s

limpar() {
  docker rm -f "$MOTOR" "$MTX" "$MTX_B" >/dev/null 2>&1 || true
  docker network rm "$REDE" >/dev/null 2>&1 || true
}

subir_mediamtx_b() {
  docker run -d --name "$MTX_B" --network "$REDE" --network-alias mediamtx_b --user "$USER_SPEC" \
    -v "$PROJECT_ROOT/$SAIDA/gravacoes:/gravacoes" \
    -e MTX_PATHDEFAULTS_RECORD=yes \
    -e MTX_PATHDEFAULTS_RECORDFORMAT=mpegts \
    -e MTX_PATHDEFAULTS_RECORDPATH=/gravacoes/%path/%Y-%m-%d_%H-%M-%S-%f \
    "$MEDIAMTX_IMAGE" >/dev/null
}

subir_motor() {
  docker run -d --name "$MOTOR" --network "$REDE" --network-alias motor --user "$USER_SPEC" \
    -e HOME=/tmp -v "$PROJECT_ROOT:/app" -w /app "$IMAGE" \
    python3 poc/03-destinos/multidestino.py --porta 9000 --formato "$FORMATO" \
      --destino "dest_a=rtmp://mediamtx:1935/live/dest_a" \
      --destino "dest_b=rtmp://mediamtx_b:1935/live/dest_b" \
      --destino "dest_c=srt://mediamtx:8890?streamid=publish:live/dest_c&mode=caller" >/dev/null
  sleep 2
}

injetar_falhas() {
  sleep "$QUEDA_S"; echo "t=${QUEDA_S}s: derruba o servidor do dest_b"; docker stop -t 0 "$MTX_B" >/dev/null
  sleep $((RETORNO_S - QUEDA_S)); echo "t=${RETORNO_S}s: servidor do dest_b volta"; docker start "$MTX_B" >/dev/null
  sleep $((CONGELA_S - RETORNO_S)); echo "t=${CONGELA_S}s: congela o servidor do dest_b"; docker pause "$MTX_B" >/dev/null
  sleep $((DESCONGELA_S - CONGELA_S)); echo "t=${DESCONGELA_S}s: descongela"; docker unpause "$MTX_B" >/dev/null
}

esperar_motor() {
  local codigo
  codigo="$(docker wait "$MOTOR")"
  docker logs "$MOTOR" >"$PROJECT_ROOT/$SAIDA/motor.log" 2>&1
  sleep 2
  docker stop "$MTX" "$MTX_B" >/dev/null
  registrar "motor encerrou com EOS (sem erro fatal)" "$codigo"
}

contar_frames() {
  docker_app ffprobe -v error -select_streams v:0 -count_packets -show_entries stream=nb_read_packets \
    -of csv=p=0 "$1" | grep -E '^[0-9]+$' | sed -n 1p
}

verificar_continuidade() {
  local destino="$1" arquivo frames minimo
  arquivo="$(gravacao_de "$destino")"
  [[ -n "$arquivo" ]] || return 0
  frames="$(contar_frames "$arquivo")"
  # 1 s de folga: início da conexão e EOS.
  minimo=$(( (DURACAO - 1) * $( [[ "$FORMATO" == p ]] && echo 60 || echo 30 ) * 1000 / 1001 ))
  echo "         frames gravados: $frames (mínimo $minimo)"
  [[ "$frames" -ge "$minimo" ]]; registrar "$destino: sem perda de frames durante a falha do dest_b" $?
}

verificar_destino_b() {
  local arquivos primeiro_pacote codigo
  arquivos="$({ find "$PROJECT_ROOT/$SAIDA/gravacoes/live/dest_b" -name '*.ts' -type f 2>/dev/null || true; } | wc -l | tr -d ' ')"
  echo "== dest_b: $arquivos gravação(ões)"
  [[ "$arquivos" -ge 2 ]]; registrar "dest_b: voltou a transmitir após a queda (nova gravação)" $?
  grep -q '"estado":"reconectando"' "$PROJECT_ROOT/$SAIDA/motor.log"; registrar "dest_b: entrou em reconectando" $?
  grep '"destino":"dest_b"' "$PROJECT_ROOT/$SAIDA/motor.log" | grep '"destination_state"' \
    | sed 's/.*"estado":"\([a-z]*\)","tentativa":\([0-9]*\).*/         estado=\1 tentativa=\2/'
  primeiro_pacote="$(docker_app ffprobe -v error -select_streams v:0 -read_intervals '%+#1' \
    -show_entries packet=flags -of csv=p=0 "$(gravacao_de dest_b)" | sed -n 1p)"
  [[ "$primeiro_pacote" == K* ]]; registrar "dest_b: gravação após a volta começa num keyframe" $?
  codigo=0; docker_app python3 poc/tools/analisar_canais.py "$(gravacao_de dest_b)" "$SAIDA/expected_estereo.json" \
    >"$PROJECT_ROOT/$SAIDA/canais_dest_b.txt" 2>&1 || codigo=$?
  registrar "dest_b: identidade do estéreo após a volta" "$codigo"
  for destino in dest_a dest_c; do
    grep "\"destination_counters\",\"programa\":\"multidestino\",\"destino\":\"$destino\"" "$PROJECT_ROOT/$SAIDA/motor.log" \
      | grep -q '"falhas":0'; registrar "$destino: nenhuma falha contabilizada no motor" $?
  done
}

main() {
  trap limpar EXIT
  preparar
  subir_mediamtx
  subir_mediamtx_b
  subir_motor
  injetar_falhas &
  local injetor=$!
  rodar_emissor || registrar "emissor" $?
  wait "$injetor" || true
  esperar_motor
  echo
  echo "Resumo da etapa 6 ($FORMATO, ${DURACAO}s):"
  for destino in dest_a dest_c; do
    verificar_destino "$destino"
    verificar_continuidade "$destino"
  done
  DESTINOS="dest_a dest_c" verificar_encode_compartilhado
  verificar_destino_b
  echo
  if ((FALHAS == 0)); then echo "ETAPA 6: OK"; else echo "ETAPA 6: $FALHAS falha(s)"; fi
  ((FALHAS == 0))
}

main
