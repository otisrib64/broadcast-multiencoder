# Continuar daqui (parado em 01/01/2027)

Anotação de trabalho. Apagar antes de abrir PR. Nada foi enviado ao GitHub e o `main` não mudou.

## O que está neste commit
1. **Áudio igual codificado uma vez só** (`program/shared_audio.rs`), com separação no ar quando a mixagem muda.
2. **H.265 convertido uma vez por quadro** e cada unidade entregue só a quem usa o fluxo.
3. **MPEG-TS dos destinos SRT montado pelo próprio motor** (`output/ts_mux.rs`), sem `mpegtsmux`. Cada destino mantém o próprio muxer, gate e fila. Taxa fixa de transporte ainda usa `mpegtsmux`.
4. **Medidor de saída mais leve** (`output/output_meter.rs`).
5. **RTMP com chunk de 4096 bytes** em vez de 128: ganho confirmado.
6. Bancadas `bench/fanout_cost.py` e `bench/shared_audio_on_air.py`.

## Números (% de um núcleo, mediana de 3 rodadas, repetidos por um segundo agente)
| Caso | Antes | Depois |
|---|---|---|
| 32 destinos SRT iguais, só o envio | 223 | 91 (2,5x) |
| 32 destinos SRT iguais, programa, só o trabalho no envio | 295 | 164 (1,8x) |
| 32 destinos SRT iguais, programa, contra a 0.3.1 | 1131 | 167 (6,8x) |
| 4 destinos SRT iguais, programa, contra a 0.3.1 | 200 | 92 (2,2x) |
| 32 destinos RTMP, programa, chunk 128 contra 4096 | 154 | 119 (1,3x) |
| Atraso de ponta a ponta, ms | 491 | 488 |

Medido antes da correção do defeito abaixo, que só muda o horário da primeira mensagem.
O modo `fast` do AAC NÃO está aqui: reprova em `bench/shared_audio_on_air.py`. Está só em `e8bddca`.

## Defeito achado pelo segundo agente, corrigido
Destino SRT caller congelava ao conectar quando o som saía antes da primeira imagem: a mensagem levava
horário zero e o gate fechava. Corrigido em `ts_mux.rs`, com teste. Depois: 0 buracos em 24 religações com
receptor atrasado e 0 em 24 com 60 ms de rede.

## Testes
- Rust: 216 passaram, 0 falharam, 4 ignorados. Python: 201. fmt e clippy limpos.
- Ponta a ponta, antes da correção: 38 de 42 cenários. As 4 reprovações também ocorrem no motor original ou vêm desta máquina.
- Isolamento e som no ar repetidos depois da correção: passaram.
Precisa de `GST_PLUGIN_PATH` com o `flvmux`, que falta no GStreamer local; dá para extrair da imagem 0.3.1.

## O que falta
- [ ] Rodar os cenários de ponta a ponta de novo, com a correção.
- [ ] RTMP com servidores reais (YouTube, Twitch).
- [ ] Teste longo, 8 programas juntos, AV1 e receptores reais.
- [ ] Menor: `shared_audio.rs` pode segurar uma faixa por cerca de 1 s se o encoder antigo perder justo a última unidade antes da troca (só lido).

## Decisões do dono
- Aprovar o áudio compartilhado (mudança estrutural)?
- Aceitar um muxer MPEG-TS próprio no lugar do `mpegtsmux`, depois de validado?
- Ouvir o modo `fast` ou descartá-lo?

## Regras
Sem push, PR ou merge sem ok. Sem Proxmox. Não mudar testes nem limites para passar.
Histórico separado por mudança: branches `perf/shared-delivery` e `worktree-agent-af485f551c40142d0`.
Evitar a porta UDP 27036 nas medições (Steam).
