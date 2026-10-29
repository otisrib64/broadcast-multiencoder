# Pesquisa: NVENC, GPU e Docker

Legenda: **[C]** comprovado · **[E]** esperado · **[A]** em aberto

**Nada deste documento foi testado em hardware.** Ainda não há host Linux com GPU NVIDIA.

## Acesso à GPU no container

- Com o **NVIDIA Container Toolkit** no host, use `deploy.resources.reservations.devices` (compose) ou `--gpus device=0`. Não é preciso `privileged`. [E]
- Para NVENC, o container precisa de `NVIDIA_DRIVER_CAPABILITIES` contendo **`video`** (monta `libnvidia-encode.so`/`libnvcuvid.so`) e `compute` (CUDA). `graphics` só é necessário se houver EGL/GL, o que é o caso da libobs e não do caminho GStreamer/CUDA. [E]
- O driver vem do **host**: a imagem não deve embutir bibliotecas do driver. A versão da imagem é independente da versão do driver, desde que o Video Codec SDK exigido seja suportado por ele. [E]
- O GStreamer `nvcodec` carrega a CUDA e o NVENC dinamicamente em runtime. A imagem compila sem o CUDA SDK e os elementos `nvh264enc`/`nvh265enc`/`nvcudah264enc` aparecem só quando há GPU. [E]

## Sessões NVENC simultâneas

- Placas **GeForce** (não qualificadas): limite de **8 sessões simultâneas por sistema, somando todas as placas não qualificadas**, segundo o NVENC Application Note do SDK 13.0. [E: [NVIDIA](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-application-note/index.html)]
- Esse limite subiu ao longo do tempo (2/3 → 5 → 8). Relatos indicam que o 8 exige driver Linux ≥ 550.54.14. [E: [fórum NVIDIA](https://forums.developer.nvidia.com/t/how-to-increase-number-of-nvenc-concurrent-sessions/169367), [Tom's Hardware](https://tomshardware.com/news/nvidia-increases-concurrent-nvenc-sessions-on-consumer-gpus)]
- Placas **profissionais** (RTX Ax000, L4, L40…): sem limite artificial; o teto é a capacidade do chip (número de engines NVENC × throughput). [E]
- Patches não oficiais que removem o limite: **não serão usados** (sem suporte, quebram a cada driver).
- Impacto no desenho: cada **perfil de vídeo** consome uma sessão por programa. Compartilhar o encode entre destinos (via `tee`) é o que mantém a contagem baixa: 4 programas × 1 perfil = 4 sessões.

## Capacidade

Não há números. A etapa 3N medirá, por GPU: sessões × resolução × FPS × preset (p1–p7) × tune × multipass × lookahead, com o uso da engine (`nvidia-smi dmon -s u`), a VRAM e a latência de encode. **Nenhuma capacidade por GPU será prometida antes disso.**

Docker não aumenta o hardware: todos os containers compartilham a GPU, o driver, as engines NVENC, a VRAM, a CPU, a memória e a rede do host.

## Dispositivos de captura

- DeckLink: `devices: ["/dev/blackmagic:/dev/blackmagic"]` + bind-mount das bibliotecas `libDeckLinkAPI.so` do host. Sem `privileged`. [E]
- NDI/OMT: rede; mDNS exige `network_mode: host` ou um discovery server.

## Qualidade comparável ao OBS

O OBS usa o mesmo NVENC. A qualidade depende dos parâmetros: preset p1–p7, tuning (HQ/LL/ULL), multipass (quarter/full), lookahead, AQ espacial/temporal, B-frames, GOP e rate control (CBR/VBR/CQP). O plano é **replicar** os parâmetros do OBS de referência no `nvh264enc` e medir VMAF/PSNR sobre a mesma fonte. [A]
