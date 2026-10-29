# Pesquisa: entradas

Legenda: **[C]** comprovado · **[E]** esperado · **[A]** em aberto

Base: GStreamer **1.28.x** (última tag estável vista: 1.28.8) e gst-plugins-rs.

## SRT (prioritária agora)

- Elementos: `srtsrc` (gst-plugins-bad) → `tsdemux` → `decodebin`/parsers. [C: elementos existem]
- Áudio em MPEG-TS: AAC (ADTS/LATM), MP2, AC-3/E-AC-3, PCM SMPTE 302M (até 8 canais por PID, **pares**), Opus. 16 canais chegam como **vários PIDs** (8×estéreo, 2×8, …) ou como um único AAC multicanal, conforme o emissor. [E]
- O programa precisa de um **mapa de entrada** declarando qual PID/canal vira qual canal discreto 1..16. Sem isso a ordem depende da ordem de descoberta dos PIDs. [E → validar na prova 4]
- Vídeo: H.264/HEVC; 1080i chega como frames entrelaçados (`interlace-mode=interleaved` ou `mixed`, `field-order`). Decodificar preserva o flag. [E]
- Dependências: libsrt (MPL-2.0). Sem hardware.
- Limites: a latência SRT (`latency`) soma ao atraso total; uma perda de pacotes acima da janela de ARQ vira um frame corrompido, não "perda de entrada".

## SDI DeckLink (prioritária depois)

- `decklinkaudiosrc` aceita `channels={8,16}` com `channel-mask=(bitmask)0` (**discreto, não posicional**). [C: `subprojects/gst-plugins-bad/sys/decklink/gstdecklinkaudiosrc.cpp:81`]
- `decklinkvideosrc` com `mode=1080i5994` / `1080p5994`; entrega `interlace-mode`, `field-order` e timecode. [E]
- Vídeo e áudio do mesmo device compartilham o relógio da placa (`decklinkvideosrc` fornece o clock). [E]
- Dependências: driver **Blackmagic Desktop Video** no host (módulo de kernel) + as bibliotecas `libDeckLinkAPI.so` montadas no container; o device é `/dev/blackmagic/*`. O SDK é proprietário: não pode ir dentro da imagem pública. [E]
- Placas candidatas: DeckLink SDI Micro, Duo 2, Quad 2, 8K Pro (várias entradas por placa). O número de canais SDI embutidos é 16 em todos os modelos atuais. [A: confirmar por modelo na doc da BMD]

## NDI

- `ndisrc` / `ndisrcdemux` (gst-plugins-rs). O NDI entrega áudio planar float com N canais **sem layout posicional**; 16 canais são suportados pelo protocolo. [E]
- Dependência: **NDI SDK/runtime** (proprietário, licença da Vizrt/NDI); carregado em runtime (`libndi.so.6`). Não redistribuir na imagem sem ler a licença. [A]
- Descoberta via mDNS: no container, `network_mode: host` ou um discovery server NDI.

## OMT (Open Media Transport)

- Protocolo aberto, **licença MIT** (`libomt`/`libomtnet`). [E: [cyomtlib](https://pypi.org/project/cyomtlib/), [gitea.com/omt](https://gitea.com/omt/.profile)]
- Não há elemento GStreamer conhecido. Há patches de 2025 para o FFmpeg (`libomt`). [E: [ffmpeg-devel](https://ffmpeg.org/pipermail/ffmpeg-devel/2025-August/347764.html)]
- No Linux, a libomt upstream aborta o processo sem o `avahi-daemon` (segundo o cyomtlib). [E]
- Caminho provável: um elemento próprio (`appsrc` + libomt) ou a entrada via FFmpeg. [A: maturidade e manutenção a avaliar antes de adotar]

## Formatos broadcast

| Formato | Vídeo | Requisitos para preservar |
|---|---|---|
| 1080p59,94 | 1920×1080, 60000/1001 | Timestamps derivados do relógio da entrada; sem `videorate` implícito |
| 1080i59,94 | 1920×1080, 30000/1001 frames (60000/1001 campos), TFF no SDI | `interlace-mode=interleaved, field-order=top-field-first`; encode entrelaçado (PAFF/MBAFF) **ou** deinterlace explícito (`deinterlace`/`yadif`) configurado |
| Cor | BT.709, range limitado (16–235) | `colorimetry=bt709` propagado até o encoder (VUI); nenhuma conversão para full range |

**Atenção:** o suporte a field encoding no NVENC depende da geração da GPU (capability `NV_ENC_CAPS_SUPPORT_FIELD_ENCODING`). [A: verificar no host]
