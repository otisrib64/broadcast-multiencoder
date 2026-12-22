# ADR 0001: Motor de mídia

- **Status:** proposto (29/10/2026). Passa a *aceito* quando as provas 3–5 (CPU) passarem; é revisado após a 3N (NVENC + comparação com o OBS).
- **Decisores:** Otis (dono), Claude (proposta)

## Contexto

Requisito central: ≥16 canais de áudio **discretos** por programa, uma matriz por destino (pares, mono→L/R, somas com ganho/mute por célula), SRT com os 16 canais e RTMP com um mix estéreo por destino. Também: contingência por corte, um container por programa, NVENC compartilhado entre containers, operação headless contínua e qualidade comparável ao OBS.

## Opções

| Critério | A. libobs modificada | B. libobs (vídeo) + áudio próprio | **C. GStreamer** | D. FFmpeg (CLI/libav) |
|---|---|---|---|---|
| 16 canais discretos | Fork do núcleo (6 mixes × 8 canais com surround) | Sim, fora da libobs | **Nativo** (`channel-mask=0`; DeckLink 16ch) | Sim (libav), sem matriz em runtime |
| Matriz por destino em runtime | Não existe; teria de ser criada | Própria | **`audiomixmatrix`**, propriedades mutáveis | `pan`/`amerge`: fixos por processo |
| Encode compartilhado entre destinos | Sim (encoder em várias saídas) | Sim | **`tee` após o encoder** | `tee` muxer; um destino falho afeta o processo |
| Isolamento de destino lento | Parcial | Parcial | **`queue` leaky + bin por destino** | Fraco |
| Contingência por corte | Cena/transição | Cena | **`fallbackswitch`** (gst-plugins-rs) | Não nativo |
| Headless em container | Xvfb/EGL obrigatório | Xvfb/EGL | **Sem contexto gráfico** (CUDA) | Sem contexto gráfico |
| NVENC | `obs-nvenc` | `obs-nvenc` | `nvcodec` (`nvh264enc`…) | `h264_nvenc` |
| Sincronismo A/V | Um relógio | **Dois relógios** a sincronizar | Um relógio de pipeline | Um processo |
| Licença | GPL | GPL | LGPL | LGPL/GPL |
| Custo de manutenção | **Alto e recorrente** | Alto | Médio | Médio (comutação em runtime é o ponto fraco) |

## Decisão (proposta)

**Opção C: GStreamer**, um processo por programa, com:
- Entrada → `fallbackswitch` (contingência) → um encoder de vídeo por perfil → `tee` → destinos.
- Áudio de 16 canais discretos → um `audiomixmatrix` por destino → encoder de áudio por destino → mux do destino.
- Cada destino num bin próprio, com `queue` limitada e reconexão com backoff, sem derrubar o pipeline.

A libobs fica como **referência de qualidade**: um OBS 33 com NVENC nos mesmos parâmetros, para comparação VMAF/PSNR.

## Consequências

- (+) O requisito central fica atendido sem fork; a contingência e o isolamento de destinos usam elementos prontos.
- (−) Não há "cenas" do OBS. Overlays futuros exigem `compositor`/`glvideomixer` ou CUDA.
- (−) A equipe precisa dominar GStreamer (pads dinâmicos, relógios, latência de pipeline, rede de segurança de `queue`).
- (?) Paridade de qualidade NVENC com o OBS: **a provar** (3N).
- (?) Field encoding no NVENC para 1080i: depende da GPU.

## Linguagens

- Provas: `gst-launch-1.0`, bash e Python (numpy) para análise.
- Motor definitivo: **Rust + gstreamer-rs** como candidato (bindings oficiais e mantidos, os mesmos dos plugins de fallback; tipos fortes; processo de longa duração sem GC). A alternativa é Python + PyGObject, se a prova mostrar que basta. Decide-se ao fim da etapa 5.
- Serviço de controle: TypeScript (Node) como candidato, falando com a Docker API e com cada motor por uma API local (HTTP + eventos).

## Adendo (29/10/2026): escopo reduzido na fase 1

A fase 1 passou a usar áudio estéreo com um mix comum e não tem "Voltamos já". Sem os 16 canais, FFmpeg ou libobs voltariam a competir. **O GStreamer foi mantido** porque:
- os 16 canais com mix por destino continuam como meta (fase 2), e trocar de motor depois sairia mais caro;
- o principal risco da fase 1 é o **isolamento de destinos e a recuperação**, que o GStreamer resolve melhor que o `tee` do FFmpeg (bin por destino, `queue` leaky, religar só o ramo afetado);
- o que já foi provado (etapas 3–4) continua valendo.

## Adendo 2 (22/12/2026): fechamento pós-pesquisa profunda (Degrau 0)

Após a campanha de auditoria de código-fonte de 12 repositórios (`pesquisa-encoder-broadcast-utopico`, 355 documentos) e validação das etapas 3–6 em CPU, ficam fechadas as decisões pendentes deste ADR:

- **Status:** **Aceito** para arquitetura capilar (Degraus 0 → 6), mantendo os gates de hardware **E1–E3** como pré-requisito para a release `v1.0.0`.
- **Motor definitivo:** **Rust + `gstreamer-rs`** (GStreamer ≥ 1.28.5 em Ubuntu 26.04 LTS, CUDA headless puro sem X11/EGL). Elimina GC em 24/7, supera a limitação `NotWritableMiniObject` do `gst-python` em pad probes e permite implementar `StromBranchGuard` nativo sem overhead.
- **Serviço de controle:** **Rust (`axum`)** no mesmo workspace do motor (compartilha tipos de configuração, estado e redação fail-closed).
- **Suíte de QA / CI:** permanece em **Python (`pytest`, `numpy`) + `TSDuck`** na imagem dedicada `docker/Dockerfile.qa`.
- **Licença oficial:** **Dual `Apache-2.0 OR MIT`** ([LICENSE-APACHE](../../LICENSE-APACHE), [LICENSE-MIT](../../LICENSE-MIT), [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)).
- **Separação de imagens (Zero-GPL na produção):** `docker/Dockerfile.engine` proíbe `gstreamer1.0-plugins-ugly`/`libx264`/`fdk-aac`/`libobs` (validado em CI); `docker/Dockerfile.qa` concentra ferramentas de teste CPU/TSDuck/FFmpeg.
- **Borda IP & HA:** 1 container por programa + sidecar opcional `MediaMTX` (MIT) + `keepalived` VRRP; para HA SDI sem SPOF, DA SDI físico (evitando `unixfdsink` em produção até validação/patch do leak de `memfd:gst-shm`).
