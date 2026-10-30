# Plano de desenvolvimento

Legenda de estado: ⬜ não iniciado · 🟨 em andamento · ✅ comprovado (com evidência) · ⏸ bloqueado por hardware

| # | Etapa | Onde | Estado | Critério de aceitação |
|---|---|---|---|---|
| 1 | Inspeção do ambiente, repo, esqueleto da documentação | Mac | ✅ | Repo privado criado; sem segredos; README com o estado |
| 2 | Pesquisa + ADR 0001 | Mac | ✅ (proposta; aceite após 3–5) | ADR com evidências; cada afirmação marcada C/E/A |
| 3 | Fonte sintética 1080p/1080i59,94 + 16 tons → arquivo (x264, Docker arm64) | Mac | ✅ CPU (29/10, ver abaixo) | ffprobe confirma cadência, `field_order`, BT.709/limitado; analisador: 16/16 canais OK, vazamento < −60 dB |
| 4 | Entrada SRT de 16 canais → preservação de ponta a ponta | Mac | 🟨 identidade ✅; sync absoluto e cadência pendentes | Analisador comprova ordem e identidade; sem soma; mapa PID→canal explícito |
| 5 | Matriz: 1 programa → 2 RTMP (MediaMTX local) com mixes diferentes | Mac | ⬜ | Cada destino com exatamente os tons esperados, ±1 dB (AAC); regra de saturação documentada |
| 6 | SRT de saída com 16 canais (8×estéreo AAC; alternativas) | Mac | ⬜ | Matriz de compatibilidade com receptores testados |
| 7 | Dois programas em containers simultâneos | Mac (CPU) | ⬜ | 1 h sem drop; reiniciar um não afeta o outro; estados/logs separados |
| 8 | Contingência + falha isolada de destino + reconexão | Mac | ⬜ | Corte para o slate após o tempo de confirmação, cadência mantida; destino morto reconecta com backoff; os outros sem drop |
| 3N–8N | NVENC: repetir 3, 7 e 8; benchmark; VMAF vs. OBS de referência | Host GPU | ⏸ | Números medidos por GPU; VMAF dentro de 1 ponto do OBS no mesmo bitrate |
| 9 | Serviço de controle, API (Companion), UI web mínima | Mac | ⬜ | Vários navegadores sincronizados; chaves nunca retornadas pela API |
| 10 | Teste de 24 h, documentação de instalação, `v0.1.0` | Host GPU | ⏸ | 24 h sem drop/vazamento; release publicada |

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

Pendências da etapa 4:
1. Compensar o priming do AAC de outro jeito (ex.: reescrever o PTS do áudio na saída do encoder com um elemento próprio, ou um mux que use o `initial_padding` do encoder) e medir de novo.
2. 1080i sem compensação (1 rodada): identidade 16/16 ✅, `field_order=tt` ✅, cor ✅. Pendentes: `r_frame_rate=30/1` (nominal deveria ser 30000/1001; VUI entrelaçado a investigar) e sync sem medição, porque o flash de 1 frame a 59,94p vira **um campo** após o `interlace` e não passa no limiar do medidor. Fazer o flash durar 2 frames (um quadro entrelaçado inteiro) no modo `i`.
