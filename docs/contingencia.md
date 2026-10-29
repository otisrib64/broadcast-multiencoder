# Contingência de vídeo

## Comportamento

- **Perda confirmada da entrada** → corte direto para o slate configurado (ex.: "Voltamos já") + silêncio nos 16 canais (áudio alternativo opcional). A saída mantém resolução, FPS, entrelaçamento e timestamps contínuos.
- Detecção pela combinação de:
  1. **estado da entrada** (erro/desconexão SRT, sinal ausente na DeckLink, `no-signal`);
  2. **chegada de frames**: nenhum frame novo por `tempo_confirmacao_falha_ms` (ex.: 1000 ms).
- Uma imagem preta ou silêncio **não** são prova de falha.
- Retorno: quando os frames voltam de forma contínua por `tempo_confirmacao_retorno_ms` (ex.: 3000 ms). Pode ser automático ou manual.
- Acionamento manual: forçar o slate / liberar o retorno, pela API (Companion) e pela UI.

## Implementação prevista [E]

`fallbackswitch` (gst-plugins-rs) com `timeout` = tempo de confirmação de falha e `restore-delay`/histerese para o retorno. O slate é gerado no mesmo formato da saída (`imagefreeze` + caps fixas). O modo manual força o pad do slate.

## O que a contingência NÃO resolve

Uma falha na **conexão com o destino** (RTMP/SRT de saída caiu) é tratada pela política de reconexão do destino. O slate só substitui a **entrada**.
