# Third-Party Notices & License Boundaries

Este projeto é licenciado sob licença dupla **`Apache-2.0 OR MIT`** ([LICENSE-APACHE](LICENSE-APACHE) / [LICENSE-MIT](LICENSE-MIT)).

## Componentes de Terceiros e Padrões Referenciados

| Componente | Licença | Forma de Uso | Notas de Conformidade |
| :--- | :--- | :--- | :--- |
| **GStreamer** (`core`, `base`, `good`, `bad`, `libav`) | LGPL-2.1+ | Linkagem dinâmica (`.so`) em runtime | Mantido dinamicamente substituível na imagem de produção (`docker/Dockerfile.engine`). |
| **`gst-plugins-rs`** (`fallbackswitch`, `livesync`, `gopbuffer`, `net/rtp`) | MPL-2.0 / MIT / Apache-2.0 (por plugin) | Plugins externos compilados por whitelist e pinados por tag/commit | Copyleft por arquivo (MPL-2.0 com Exhibit B). Não mesclar arquivos MPL-2.0 com código GPL. |
| **`libsrt`** | MPL-2.0 | Biblioteca dinâmica via `gst-plugins-bad` | Copyleft por arquivo, sem modificação local. |
| **`Eyevinn/strom`** | MIT OR Apache-2.0 | Referência de padrões arquiteturais (`srt_uri_check`, `wait-for-connection`, `StromBranchGuard`, `liveaudiorouter`) | Copyright (c) Eyevinn Technology AB. |
| **`bluenviron/mediamtx`** | MIT | Sidecar opcional em container separado | Copyright (c) 2019 aler9. |
| **`TSDuck`** | BSD-2-Clause | Ferramenta externa apenas em `docker/Dockerfile.qa` / CI | Fora da imagem de produção. |
| **`nv-codec-headers`** | MIT | Headers para acesso a NVENC/NVDEC em runtime | Driver proprietário vem do host. |

## Fronteiras Obrigatórias de Imagem (Zero-GPL / Sem SDKs Proprietários Embutidos)

1. **Imagem de produção (`docker/Dockerfile.engine`):**
   - **Proibido** incluir `gstreamer1.0-plugins-ugly`, `libx264`, `libx265`, `fdk-aac`, `libobs` ou builds FFmpeg `--enable-gpl`/`--enable-nonfree`.
   - Gate automatizado no build e no CI falha imediatamente se qualquer pacote proibido for detectado.
2. **Imagem de QA/Bancada (`docker/Dockerfile.qa`):**
   - Uso exclusivo em testes, CI e validação em CPU (contém `ffmpeg`, `x264enc`, `pytest`, `TSDuck`). **Não redistribuir como imagem de produção.**
3. **SDKs proprietários (Blackmagic DeckLink, NVIDIA Driver/CUDA Runtime, NDI SDK):**
   - **Nunca** versionar neste repositório nem embutir em imagens Docker publicadas.
   - Devem ser instalados no host Linux pelo operador e expostos em runtime via NVIDIA Container Toolkit ou mounts `:ro` explícitos.
