# Pesquisa: libobs como motor

Versão analisada: **OBS Studio 33.0.1** (tag publicada em 29/10/2026), via GitHub `obsproject/obs-studio`.

Legenda: **[C]** comprovado no código ou em teste · **[E]** esperado, a confirmar · **[A]** em aberto

## 1. Limites de áudio

| Fato | Fonte | Status |
|---|---|---|
| `#define MAX_AUDIO_MIXES 6` | `libobs/media-io/audio-io.h:28` | [C] |
| `#define MAX_AUDIO_CHANNELS 8` | `libobs/media-io/audio-io.h:29` | [C] |
| `TOTAL_AUDIO_SIZE = MAX_AUDIO_MIXES * MAX_AUDIO_CHANNELS * AUDIO_OUTPUT_FRAMES * sizeof(float)` | `audio-io.h:33` | [C] |
| Layouts `SPEAKERS_MONO … SPEAKERS_7POINT1` (FL, FR, FC, LFE, RL, RR, SL, SR) | `audio-io.h:67-74` | [C] |
| `MAX_CHANNELS 64` são **canais de vídeo/cena** da saída, não canais de áudio | `libobs/obs-defs.h:21` | [C] |

Consequências:
- **16 canais discretos não cabem** em um mix da libobs (máximo de 8), e os 8 têm semântica de alto-falante. O layout de saída é global por instância (`obs_audio_info.speakers`) e as fontes são reamostradas e remixadas para ele (o resampler da libobs usa swresample com layouts posicionais). Canais "discretos" passariam por uma matriz de surround. [C para o limite; E para o detalhe do remix: verificar `audio-resampler-ffmpeg.c` na prova, se a libobs voltar a ser considerada]
- Seis mixes por instância limitam a **6 destinos com mixagens diferentes** por programa.
- O roteamento fonte→mix é uma máscara de bits por fonte (`obs_source_set_audio_mixers`), não uma matriz canal→canal com ganho por célula. A matriz exigida (R-AU-3/4) não existe no núcleo.

## 2. Entradas e saídas

| Módulo | Restrição | Status |
|---|---|---|
| `plugins/decklink` | Formatos de canal: nenhum, 2.0, 2.1, 4.0, 4.1, 5.1, 7.1 (`const.h:30-37`). Máximo de 8 canais, mapeados para surround. | [C] |
| `obs-ffmpeg` (media source) | Lê SRT/TS via libavformat; o áudio é convertido para o layout global. | [E] |
| `obs-outputs` (RTMP) | Uma faixa de áudio por saída RTMP (o FLV clássico). | [E] |
| `obs-ffmpeg-mux` / saída ffmpeg | Aceita várias faixas (até 6 mixes) em MPEG-TS/SRT. | [E] |

## 3. Contexto gráfico (Linux, headless)

- `libobs/obs-nix-platform.h:27-29` define só `OBS_NIX_PLATFORM_X11_EGL` e `OBS_NIX_PLATFORM_WAYLAND`. [C]
- A libobs renderiza toda a composição em GPU (`libobs-opengl`). Sem display, é preciso **Xvfb** (ou um compositor Wayland headless) com EGL apontando para a GPU NVIDIA. [E: não testado; o risco é o EGL cair em Mesa/llvmpipe dentro do container sem `NVIDIA_DRIVER_CAPABILITIES=graphics`]
- `plugins/obs-nvenc` contém `nvenc-cuda.c` e `nvenc-opengl.c`: NVENC nativo no Linux, com caminho de textura GL. [C: existência; E: funcionamento em container]

## 4. Compartilhar o vídeo codificado

A libobs permite que **um mesmo `obs_encoder_t` de vídeo seja ligado a várias saídas** (é assim que stream + gravação compartilham o encoder). Cada saída tem seu encoder de áudio, ligado a um dos 6 mixes. [E: comportamento conhecido da API `obs_output_set_video_encoder`; não testado aqui]

## 5. Uso como biblioteca

- Uma aplicação própria pode carregar só os módulos necessários (`obs_load_all_modules2` com filtro, ou `obs_open_module` por módulo). [E]
- Plugins compilados para o OBS dependem de ABI da libobs + `obs-frontend-api`. Plugins que exigem `obs-frontend-api` (UI) **não** funcionam numa aplicação sem o frontend Qt. [E]
- Licença **GPL-2.0-or-later**: uma aplicação que linka a libobs é obra derivada e precisa ser distribuída sob a GPL. [C: `COPYING`]

## 6. Comparação das três rotas com libobs

| Rota | O que muda | Custo | Risco |
|---|---|---|---|
| Modificar a libobs para 16 canais discretos | `audio-io`, buffers, layouts, resampler, mixes, todos os encoders/outputs de áudio, plugin DeckLink | Alto e **recorrente** (rebase a cada release; o upstream não deve aceitar porque contraria o modelo de layouts) | Alto: regressões sutis de sync/remix |
| libobs para o vídeo + áudio próprio | Captura de áudio fora da libobs; mux próprio; sincronização explícita entre dois relógios | Alto: duas pilhas de mídia | Alto: drift A/V, e a captura SDI (vídeo + áudio no mesmo device) teria de ser dividida |
| libobs sem modificação | Nada | Baixo | **Não atende** a R-AU-1 (16 discretos) nem a R-AU-8 com mais de 6 destinos |

**Conclusão:** a libobs não atende ao requisito central sem um fork profundo. Ela continua útil como **referência de qualidade**: um OBS 33 de referência com NVENC, nos mesmos parâmetros, comparado por VMAF contra o motor escolhido (etapa 3N).
