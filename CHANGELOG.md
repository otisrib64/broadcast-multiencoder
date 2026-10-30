# Changelog

Formato baseado em [Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/); versões seguem [SemVer](https://semver.org/lang/pt-BR/).

## [Não publicado]

## [0.1.0] - 2026-10-30 (pré-release)

Primeira prova funcional validada em CPU (etapas 3–6 da fase 1). Não é um produto: são provas reproduzíveis do motor de mídia.

### Alterado
- `medir_sync.py` mede por campo em vídeo entrelaçado; `verificar_cadencia.py` trata o wraparound de 33 bits do PTS e tem tolerância configurável.
- Escopo dividido em fases: a fase 1 usa estéreo com um mix comum e keep-alive; 16 canais com mix por destino e "Voltamos já" viram metas da fase 2.

### Adicionado
- Estrutura inicial do repositório, requisitos consolidados, plano por etapas, riscos e ADR 0001 (proposta).
- Pesquisa técnica: limites de áudio da libobs 33.0.1, entradas, NVENC/Docker e licenças.
- Prova 03 (etapa 6): cada destino num pipeline próprio, com reconexão exponencial, recomeço em keyframe e estado baseado nas estatísticas do sink; teste com queda, volta e congelamento de um servidor.
- Prova 03: um encode compartilhado por 2 RTMP + 1 SRT, com verificação de bitstream idêntico entre destinos.
- Prova 02: entrada SRT com mapa PID→canal, marcadores de sync e medidor de sync.
- Prova 01: fonte sintética 1080p59,94/1080i59,94 com 16 tons identificáveis e analisador de canais.

### Limitações conhecidas (0.1.0)
- Só CPU (x264). NVENC, sessões por GPU e qualidade vs. OBS **não validados** (não há host NVIDIA).
- Sem keep-alive da entrada, sem API/UI, sem execução de 2 programas simultâneos.
- Testes de até 30 s, numa máquina, sem perda de rede simulada.
- 1080i: o offset A/V salta um campo em transmissões longas (dentro de 1 quadro); causa em verificação.
