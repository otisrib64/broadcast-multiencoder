# Plano de desenvolvimento

Legenda de estado: ⬜ não iniciado · 🟨 em andamento · ✅ comprovado (com evidência) · ⏸ bloqueado por hardware

| # | Etapa | Onde | Estado | Critério de aceitação |
|---|---|---|---|---|
| 1 | Inspeção do ambiente, repo, esqueleto da documentação | Mac | ✅ | Repo privado criado; sem segredos; README com o estado |
| 2 | Pesquisa + ADR 0001 | Mac | ✅ (proposta; aceite após 3–5) | ADR com evidências; cada afirmação marcada C/E/A |
| 3 | Fonte sintética 1080p/1080i59,94 + 16 tons → arquivo (x264, Docker arm64) | Mac | ✅ CPU (29/10, ver abaixo) | ffprobe confirma cadência, `field_order`, BT.709/limitado; analisador: 16/16 canais OK, vazamento < −60 dB |
| 4 | Entrada SRT de 16 canais → preservação de ponta a ponta | Mac | ⬜ | Analisador comprova ordem e identidade; sem soma; mapa PID→canal explícito |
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
