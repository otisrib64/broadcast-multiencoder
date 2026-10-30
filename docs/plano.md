# Plano de desenvolvimento

Legenda de estado: ⬜ não iniciado · 🟨 em andamento · ✅ comprovado (com evidência) · ⏸ bloqueado por hardware

### Fase 1 (escopo atual: estéreo, sem "Voltamos já")

| # | Etapa | Onde | Estado | Critério de aceitação |
|---|---|---|---|---|
| 1 | Inspeção do ambiente, repo, esqueleto da documentação | Mac | ✅ | Repo privado criado; sem segredos; README com o estado |
| 2 | Pesquisa + ADR 0001 | Mac | ✅ (GStreamer mantido; ver adendo no ADR) | ADR com evidências; cada afirmação marcada C/E/A |
| 3 | Fonte sintética 1080p/1080i59,94 + tons identificáveis → arquivo | Mac | ✅ CPU | ffprobe confirma cadência, `field_order`, cor; analisador OK |
| 4 | Entrada SRT → saída, com sync A/V | Mac | ✅ CPU (1080p 3/3, 1080i 2/2) | Sync < 1 frame; cadência nominal correta em p e i |
| 5 | Um encode (vídeo + estéreo) compartilhado por N destinos (2 RTMP via MediaMTX + 1 SRT) | Mac | ✅ CPU (1080p 2/2, 1080i 2/2) | Os 3 destinos recebem o mesmo conteúdo; um único encode de vídeo e um de áudio |
| 6 | **Destinos isolados**: pipeline próprio por destino + reconexão com backoff | Mac | ✅ CPU (1080p 2/2, 1080i 1/1) | Derrubar/estrangular 1 destino: os outros sem drop; o destino volta sozinho no próximo keyframe |
| 7 | **Keep-alive da entrada**: entrada some → saída continua (último frame/preto + silêncio); entrada volta → timestamps contínuos | Mac | ⬜ | Os destinos RTMP não caem durante 60 s sem entrada; sem salto de PTS na saída |
| 8 | Dois programas em containers simultâneos | Mac (CPU) | ⬜ | 1 h sem drop; reiniciar um não afeta o outro |
| 9 | Serviço de controle, API (Companion), UI web mínima | Mac | ⬜ | Vários navegadores sincronizados; chaves nunca retornadas pela API |
| 10 | NVENC + benchmark + VMAF vs. OBS; teste de 24 h; `v1.0.0` | Host GPU | ⏸ | Números medidos; 24 h sem drop/vazamento |

`v0.1.0` (pré-release) quando as etapas 3–6 estiverem ✅ em CPU.

### Fase 2 (metas, não iniciadas)

| Meta | Base já existente |
|---|---|
| 16 canais discretos + mix por destino (`audiomixmatrix`) | Analisador de canais, mapa PID→canal, matriz via PyGObject (provados nas etapas 3–4) |
| "Voltamos já" (`fallbackswitch`, compilado na imagem) | `docs/contingencia.md`; o keep-alive da fase 1 é o mesmo ponto do pipeline |
| SDI DeckLink (16 canais), NDI, OMT | `docs/pesquisa/entradas.md` |
| Preview no painel | `docs/arquitetura.md` (seção Futuro) |

## Sinais de teste

- **Identidade de canal:** canal *n* = um tom senoidal com frequência prima única (211…1709 Hz, −20 dBFS). Nenhuma frequência é harmônica de outra, então a soma, a troca e o vazamento ficam visíveis na FFT de cada saída. Fonte única: `poc/01-sintetica/canais.py`.
- **Ganho:** o nível de cada tom na saída é comparado ao ganho esperado da célula da matriz.
- **Sync A/V** (a partir da etapa 4): flash branco + bip de 40 ms, uma vez por segundo; mede-se o desvio entre o frame do flash e o onset do bip na saída (meta: < 1 frame).

## Política de versão

- `v0.1.0` (pré-release) quando as etapas 3–5 estiverem ✅ em CPU, com o NVENC declarado como pendente.
- Cada release: tag Git, GitHub Release (alterações, limitações, validações feitas), imagem com o label `org.opencontainers.image.revision` e uma tag imutável (`0.1.0`, `sha-<curto>`); `latest` nunca é a única tag.
- O formato de config tem `config_version`; uma mudança incompatível incrementa o número e documenta a migração.

## CI

| Verificação | CI (GitHub Actions) | Exige hardware |
|---|---|---|
| Testes do analisador (pytest) | ✅ | — |
| Build da imagem CPU | ✅ | — |
| Prova 3 completa em CPU (gerar + analisar) | ✅ (amd64) | — |
| NVENC, sessões, VMAF | — | GPU NVIDIA |
| Entrada SDI | — | DeckLink |
| Teste de 24 h / carga | — | Host dedicado |

## Evidências

### Etapa 3 em CPU (29/10/2026, Mac arm64, OrbStack, GStreamer 1.26.2 / Debian trixie)

| Verificação | 1080p59,94 | 1080i59,94 |
|---|---|---|
| ffprobe vídeo | h264 1920×1080, `60000/1001`, `progressive` | h264 1920×1080, `30000/1001`, `field_order=tt` |
| Cor | bt709 / bt709 / bt709, range `tv` | idem |
| MKV de referência (1 faixa PCM S24 de 16 canais) | 16/16 OK a −20,0 dBFS | 16/16 OK |
| TS com 8 PIDs AAC estéreo 48 kHz | 16/16 OK, cada par no PID certo | 16/16 OK |
| Teste negativo (canais 5↔6 trocados + canal 1 somado no 2) | analisador acusou `troca` e `soma indevida`, exit 1 | — |

Notas:
- O `matroskamux` aceita PCM de 16 canais com `channel-mask=0` (comprovado).
- No `gst-launch`, o `audiomixmatrix` não aceita a propriedade `matrix` (o parser não converte matriz aninhada para GValueArray). A seleção de pares usa `audioconvert mix-matrix` explícito. O motor em código deve usar a API direta (a confirmar na etapa 5).
- Pendente nesta etapa: NVENC (3N) e o marcador de sync A/V (entra na etapa 4).

### Etapa 4 em CPU (29/10/2026): emissor SRT → `motor_poc.py` → TS (x264 + 8×AAC)

| Verificação | Resultado |
|---|---|
| Identidade dos 16 canais após SRT + decode + `audiomixmatrix` + re-encode | ✅ 16/16 em 3 de 3 rodadas |
| Mapa PID→canal explícito (independe da ordem dos pads/PMT) | ✅ a PMT do emissor lista 0x106 antes de 0x105; o motor mapeia certo |
| Troca de versão da PMT (o tsdemux recria os pads do programa) | ✅ o PID é religado ao mesmo ramo (`pid_relinked`), sem derrubar o motor |
| `audiomixmatrix.matrix` via PyGObject (`Gst.ValueArray`, exige `python3-gst-1.0`) | ✅ comprovado; o ramo é montado em código antes de ligar |
| Sync A/V **na saída do emissor** (1 geração AAC, captura crua) | +21,0 ms constante = priming do AAC (1024 amostras) |
| Sync A/V **na saída do motor** | +22,9 a +25,2 ms ⇒ o motor acrescenta **+1,9 a 4,2 ms** (< 1 frame) |
| Cadência de saída (`r_frame_rate`) | ⚠️ 60000/1001 em 2 rodadas e **60/1 em 2** (média sempre 60000/1001), ainda em investigação |

Lições registradas:
- O `interleave` numera os canais pela **ordem em que os pads são pedidos**, não pelo nome `sink_N`. Com o `parse_launch`, essa ordem varia; os pads devem ser pedidos em código, em ordem fixa (corrigido no emissor; o motor já fazia isso). A PoC 01 (`gst-launch`) depende da ordem da descrição.
- O remux do ffmpeg com `-c copy` para MPEG-TS **renumera os PIDs**. Capturas para análise por PID devem ser cruas (`srtsrc ! filesink`).
- No PyGObject, buffers em pad probe não são graváveis. Os marcadores usam GstController (`videobalance.brightness`, `volume.volume`) por timestamp.

Rodada de verificação após as correções (29/10, mesmo host):

| Configuração | Rodadas | Sync na saída do motor | `r_frame_rate` |
|---|---|---|---|
| Caps fixas + VUI, **sem compensação** | 3 | **+22,3 ms** estável (variação < 0,3 ms) | ✅ 60000/1001 em 3/3 |
| Caps fixas + VUI, **com compensação** via `Pad.set_offset(+21,3 ms)` no vídeo antes do mux | 3 | +22,0 / **+46,8** / +22,7 ms (instável) | ❌ 60/1 em 2/3 |
| 1080i, com compensação | 2 | falha | ❌ 30/1 |

Conclusões:
- A cadência intermitente foi resolvida pelas caps fixas antes do `x264enc` + VUI (comprovado sem compensação).
- **A compensação por `Pad.set_offset` foi rejeitada**: desestabiliza o mux. Ela continua no código só como opção experimental, com padrão 0.
- O sync absoluto continua em +22,3 ms (≈ priming AAC de uma geração + 1 ms). O critério < 1 frame ainda **não** é atendido.

Fechamento da etapa 4 (29/10, mesmo host, emissor e motor compensando 1024 amostras):

| Formato | Rodadas | Identidade 16 ch | Sync A/V (saída do motor) | Cadência (VUI + jitter de PTS) | Cor / campos |
|---|---|---|---|---|---|
| 1080p59,94 | 3/3 ✅ | ✅ | +1,7 / +2,3 / +2,7 ms (≈ 0,1–0,17 frame) | ✅ VUI 60000/1001; desvio máx. 11,5–17,5 ticks | ✅ BT.709 limitado, progressivo |
| 1080i59,94 | 2/2 ✅ | ✅ | −15,4 / +6,4 ms (≈ −0,46 / +0,19 quadro) | ✅ VUI 30000/1001; desvio máx. 53–65 ticks | ✅ BT.709 limitado, `tt` |

Como foi resolvido:
- **Priming do AAC:** um `identity` após cada `avenc_aac` adianta PTS/DTS em 1024 amostras (21,333 ms) no `handoff`, e um probe anterior, só de leitura, descarta os pacotes que contêm apenas priming. No gst-python 1.26, `buffer.pts` é imutável em pad probes (`NotWritableMiniObject`), mas gravável no `handoff`.
- **Cadência:** o `r_frame_rate` do ffprobe é uma heurística que vira 60/1 com 1 tick de jitter. O critério passou a ser `poc/tools/verificar_cadencia.py`: timing do VUI + desvio máximo dos PTS ≤ 1 ms.

Observações (não bloqueiam):
- No início de uma entrada SRT ao vivo, alguns frames saem até ~0,3 ms (1080p) / ~0,7 ms (1080i) mais curtos. Hipótese: correção de skew de relógio do `tsdemux`. **Motor definitivo:** re-temporizar a saída em cadência exata, preservando a relação A/V.
- Em 1080i, o offset varia cerca de um campo entre rodadas. Hipótese: alinhamento do marcador de 59,94p com o par de campos, que depende do frame em que a fonte ao vivo começa. Fica dentro de meio quadro.

### Etapa 5 em CPU (30/10/2026): um encode → 2 RTMP + 1 SRT (MediaMTX local, gravando o recebido)

| Verificação | 1080p59,94 (2 rodadas) | 1080i59,94 (2 rodadas) |
|---|---|---|
| Estéreo comum (canais 1–2) correto nos 3 destinos | ✅ | ✅ |
| Sync A/V em cada destino | +1,0 a +2,0 ms | dentro de 1 quadro |
| Cadência (VUI + PTS) | ✅ SRT ≤ 1 ms; RTMP ≤ 2 ms | ✅ (máx. 123 ticks = 1,37 ms no RTMP) |
| **Um único encode**: pacotes de vídeo idênticos entre os destinos | ✅ **100 %** (≈ 700 pacotes por destino) | ✅ 100 % |

Achados:
- O `flvmux` exige H.264 `avc`/AAC `raw` e o `mpegtsmux` `byte-stream`/ADTS. Um parser único antes do `tee` gera `not-negotiated`; há um parser **por destino** (só reempacota).
- O `rtmp2sink` exige `rtmp://host/aplicação/stream` (por exemplo, `live/dest_a`).
- O FLV tem timestamps em ms inteiros: em 29,97 fps, 33,367 ms vira 33/34 ms. A tolerância de cadência no RTMP é de 2 ms.
- PTS de MPEG-TS tem 33 bits; com o offset de 1000 h do `x264enc`, o PTS dá a volta no meio do arquivo. O verificador agora desembrulha os 33 bits.
- **Intermitente (1 de 5 rodadas):** o MediaMTX fechou a conexão RTMP de um destino perto do fim e o erro **encerrou o pipeline inteiro**. Esse é o problema da etapa 6 (destinos isolados).

### Etapa 6 em CPU (30/10/2026): destinos isolados com reconexão

**Desenho:** cada destino roda num **pipeline próprio**. O pipeline do encode entrega amostras por `appsink` (sem sync, descarta se cheio), e o destino as recebe por `appsrc` (máx. 2 s, `leaky-type=downstream`, `handle-segment-change=true`). Motivo: com `tee → queue → sink` no mesmo pipeline, um sink com erro devolve `FLOW_ERROR` ao `tee`, que derruba o encoder e todos os destinos (foi a falha intermitente da etapa 5). Ao falhar, só o pipeline daquele destino é descartado e recriado com espera exponencial (1, 2, 4… até 30 s, jitter ±20 %). Na volta, nada sai até o primeiro keyframe, e um keyframe é pedido ao encoder. O estado "transmitindo" só vale quando o sink prova a conexão (RTMP: `in-bytes-total > 0`; SRT: `bytes-sent-total > 0`).

**Teste (30 s):** `dest_a` (RTMP) e `dest_c` (SRT) num MediaMTX; `dest_b` (RTMP) em outro. Em t=6 s o servidor do `dest_b` é derrubado; em t=14 s volta; de t=20 a 24 s fica congelado (`docker pause`).

| Verificação | 1080p (2 rodadas) | 1080i (1 rodada) |
|---|---|---|
| `dest_a`/`dest_c`: frames gravados (mínimo = duração − 1 s) | 1790–1792 / 1777–1778 (mín. 1738) ✅ | 895 / 889 (mín. 869) ✅ |
| `dest_a`/`dest_c`: cadência sem buracos durante a falha | ✅ | ✅ |
| `dest_a`/`dest_c`: sync, identidade, encode idêntico (100 %) | ✅ | ✅ |
| `dest_a`/`dest_c`: nenhuma falha contabilizada | ✅ | ✅ |
| `dest_b`: reconectando → tentativas 1–3 falham com o servidor fora → tentativa 4 conecta | ✅ | ✅ |
| `dest_b`: gravação após a volta começa num keyframe, com o estéreo correto | ✅ | ✅ |

Achados:
- O `appsrc.push-sample` ignora o segmento da amostra por padrão. Sem `handle-segment-change=true`, o vídeo (deslocado 1000 h pelo x264enc) e o áudio ficam a horas de distância no mux do destino.
- **Instrumento em 1080i:** medir o flash por quadro entrelaçado é ambíguo (se a fase campo/quadro muda, o detector pula 1 quadro). O `medir_sync.py` agora mede **por campo** (`separatefields`) quando o vídeo é entrelaçado; o critério continua sendo 1 quadro.
- **Pendente de verificação:** com a medição por campo, o offset em 1080i salta **um campo** (~16,7 ms) no meio de transmissões de 30 s, sempre dentro de 1 quadro. Hipótese: o elemento `interlace` do emissor de teste, ao vivo, desliza a fase. Confirmar medindo a captura crua do emissor.
