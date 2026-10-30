# Changelog

Formato baseado em [Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/); versões seguem [SemVer](https://semver.org/lang/pt-BR/).

## [Não publicado]

### Alterado
- Escopo dividido em fases: a fase 1 usa estéreo com um mix comum e keep-alive; 16 canais com mix por destino e "Voltamos já" viram metas da fase 2.

### Adicionado
- Estrutura inicial do repositório, requisitos consolidados, plano por etapas, riscos e ADR 0001 (proposta).
- Pesquisa técnica: limites de áudio da libobs 33.0.1, entradas, NVENC/Docker e licenças.
- Prova 03: um encode compartilhado por 2 RTMP + 1 SRT, com verificação de bitstream idêntico entre destinos.
- Prova 02: entrada SRT com mapa PID→canal, marcadores de sync e medidor de sync.
- Prova 01: fonte sintética 1080p59,94/1080i59,94 com 16 tons identificáveis e analisador de canais.
