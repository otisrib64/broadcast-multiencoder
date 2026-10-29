# Pesquisa: licenças e redistribuição

Isto não é parecer jurídico; serve para decidir o que pode entrar na imagem Docker.

| Componente | Licença | Pode ir na imagem? | Observação |
|---|---|---|---|
| GStreamer core / base / good | LGPL-2.1+ | Sim | Linkagem dinâmica |
| gst-plugins-bad (srt, decklink, nvcodec, mpegtsmux) | LGPL-2.1+ | Sim | |
| gst-plugins-ugly (x264enc) | GPL (via libx264) | Sim, mas a imagem passa a conter GPL | Usado só no perfil CPU/teste |
| gst-plugins-rs (fallbackswitch, livesync, ndi) | MPL-2.0 / LGPL / Apache (por plugin) | Sim | Verificar por plugin |
| libsrt | MPL-2.0 | Sim | |
| FFmpeg (ferramentas de teste) | LGPL/GPL conforme o build | Sim (sem `--enable-nonfree`) | `fdk-aac` é nonfree: **não redistribuir** |
| libobs / OBS | GPL-2.0-or-later | Sim, se a aplicação for GPL | Só como referência, fora da imagem principal |
| NVIDIA driver / libnvidia-encode | Proprietária | **Não**: vem do host via Container Toolkit | |
| nv-codec-headers | MIT | Sim | |
| Blackmagic Desktop Video / DeckLink SDK | EULA proprietária | **Não** embutir na imagem pública | Montar a partir do host |
| NDI SDK | Licença NDI proprietária | **Não** embutir sem revisar a licença | Montar a partir do host |
| libomt (OMT) | MIT | Sim | Maturidade a avaliar |
| MediaMTX | MIT | Sim (container separado) | Opcional |

Codificador AAC: o `avenc_aac` (FFmpeg nativo, LGPL) e o `fdkaacenc` (licença FDK, não livre) são as opções. A comparação de qualidade fica para a etapa 5. A licença do próprio projeto fica para decidir quando houver código de produção; enquanto o motor não linkar a libobs, LGPL/MIT continuam possíveis.
