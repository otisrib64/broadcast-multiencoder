# Continuar daqui (parado em 01/01/2027)

Anotação de trabalho. Apagar antes de abrir PR. Nada foi enviado ao GitHub e o `main` não mudou.

## O que está neste commit
1. **Áudio igual codificado uma vez só** (`program/shared_audio.rs`), com separação no ar quando a mixagem muda.
2. **H.265 convertido uma vez por quadro** e cada unidade entregue só a quem usa o fluxo.
3. **MPEG-TS dos destinos SRT montado pelo próprio motor** (`output/ts_mux.rs`), sem `mpegtsmux`. Cada destino mantém o próprio muxer, gate e fila. Taxa fixa de transporte ainda usa `mpegtsmux`.
4. **Medidor de saída mais leve** (`output/output_meter.rs`).
5. **RTMP com chunk de 4096 bytes** em vez de 128: EXPERIMENTO, sem ganho confirmado. Medir ou desfazer.
6. Bancadas `bench/fanout_cost.py` e `bench/shared_audio_on_air.py`.

## Números (% de um núcleo)
| Caso | Antes | Depois | Origem |
|---|---|---|---|
| 32 destinos SRT iguais, só o envio (item 3) | 221 | 94 (2,3x) | agente, 3 rodadas, NÃO repetido |
| 32 destinos SRT iguais, programa (item 3) | 295 | 172 (1,7x) | agente, 3 rodadas, NÃO repetido |
| Thread de fan-out, 32 destinos (item 4) | 7,7 | 6,7 | agente, 3 rodadas, NÃO repetido |
| 4 destinos iguais, programa (item 1 + modo rápido) | 190 | 83 | repetido |
| 32 destinos iguais, programa (item 1 + modo rápido) | 1149 | 277 | repetido |

As duas últimas linhas incluem o modo `fast` do AAC, que NÃO está aqui: reprova em
`bench/shared_audio_on_air.py` (-17 dB, limite -20). Ele está só no commit `e8bddca`.
Não chegou a 10x no envio. O agente foi interrompido antes de terminar e de entregar o relatório.

## Testes
`cargo test --workspace --release`: 215 passaram, 0 falharam, 4 ignorados (medições).
Precisa de `GST_PLUGIN_PATH` com o `flvmux`, que falta no GStreamer local; dá para extrair da imagem 0.3.1.

## O que falta
- [ ] Medir o chunk do RTMP. Pista: 73 de uns 118 pontos do RTMP estão no `rtmp2sink`.
- [ ] Validar o muxer novo: atraso de ponta a ponta, PCR, PAT/PMT, continuity counters, imagem e som decodificados, receptor lento, morto, reconectando e atrasado. Não há relatório do agente sobre isso.
- [ ] Rodar de novo `bench/shared_audio_on_air.py`, fmt, clippy, testes Python e `tests/e2e`.
- [ ] Segundo agente, pedido pelo dono: repetir as medições e procurar defeitos.
- [ ] Medir 1, 4, 8 e 32 destinos, mixagens iguais e diferentes, com o conjunto final.
- [ ] Teste longo, 8 programas juntos e receptores reais.

## Decisões do dono
- Aprovar o áudio compartilhado (mudança estrutural)?
- Aceitar um muxer MPEG-TS próprio no lugar do `mpegtsmux`, depois de validado?
- Ouvir o modo `fast` ou descartá-lo?

## Regras
Sem push, PR ou merge sem ok. Sem Proxmox. Não mudar testes nem limites para passar.
Histórico separado por mudança: branches `perf/shared-delivery` e `worktree-agent-af485f551c40142d0`.
Evitar a porta UDP 27036 nas medições (Steam).
