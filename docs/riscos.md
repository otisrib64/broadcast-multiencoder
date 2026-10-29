# Riscos, pendências e limitações

Atualizado em 29/10/2026.

## Pendências bloqueantes

| # | Pendência | Bloqueia | Ação |
|---|---|---|---|
| P1 | **Não há host Linux com GPU NVIDIA** | Etapas 3N–8N, 10; qualquer afirmação sobre NVENC, sessões, VRAM e qualidade vs. OBS | Definir o hardware (GeForce tem limite de 8 sessões por sistema; placas profissionais não) |
| P2 | Formato de 16 canais aceito pelo receptor SRT real | Aceite da etapa 6 | Identificar o receptor (vMix, decoder de hardware, outro encoder) e testar |
| P3 | Placa DeckLink para a entrada SDI | Entrada SDI | Escolher o modelo; instalar o Desktop Video no host |

## Riscos técnicos

| Risco | Prob. | Impacto | Mitigação |
|---|---|---|---|
| Qualidade NVENC no GStreamer inferior à do OBS por diferença de parâmetros | Média | Alto | Replicar os parâmetros do OBS; medir VMAF; se não alcançar, estudar o `nvcudah264enc` ou um encoder próprio via libavcodec |
| Field encoding (1080i) indisponível no NVENC da GPU escolhida | Média | Médio | Deinterlace explícito configurável, ou 1080p na saída |
| `fallbackswitch` com comportamento inesperado com fonte ao vivo e 16 canais | Baixa | Alto | Prova dedicada (etapa 8); alternativa com `input-selector` + watchdog próprio |
| Reconexão de destino interfere no pipeline (`tee` bloqueado) | Média | Alto | Bin isolado por destino com `queue` leaky; teste de falha isolada (etapa 8) |
| Receptores RTMP/plataformas rejeitam AAC multicanal | Alta | Baixo | RTMP sempre estéreo por destino (decisão) |
| Drift de áudio em fontes SRT de relógio diferente | Média | Alto | Medir na prova 4; `audiorate`/ressampling explícito, se necessário |
| Licenças de SDK (DeckLink, NDI) impedem distribuir a imagem completa | Certa | Baixo | Montar do host; documentar |
| `fallbackswitch` (gst-plugins-rs) **não é empacotado no Debian trixie** | Certa | Médio | Estágio de build com cargo na imagem, versão fixada (etapa 8) |
| VM do Docker no Mac com ~1 GB de RAM limita as provas em CPU | Alta | Baixo | Durações curtas; aumentar a memória do OrbStack se preciso |

## Limitações conhecidas (por decisão)

- RTMP: um mix estéreo AAC por destino.
- Primeira versão sem preview, cenas, overlays, browser source ou scripts.
- Nenhuma capacidade por GPU é prometida antes do benchmark.
