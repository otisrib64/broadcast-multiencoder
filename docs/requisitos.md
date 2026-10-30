# Requisitos consolidados

## Glossário

| Termo | Definição |
|---|---|
| **Programa de vídeo** (programa) | Um sinal de vídeo e seus canais de áudio associados, vindos de uma entrada. Unidade de isolamento: um processo/container por programa. |
| **Canal de áudio** | Um sinal mono discreto, identificado pela posição na entrada (1..N) e por um nome. Sem semântica de alto-falante. |
| **Faixa** (track) | Um fluxo de áudio elementar dentro de um container de saída (ex.: um PID de áudio no MPEG-TS). Uma faixa pode ter 1, 2 ou N canais. |
| **Mix** | Uma matriz que gera canais de saída (ex.: L/R) a partir dos canais de entrada, com ganho e mute por contribuição. |
| **Perfil de vídeo** | O conjunto codec + resolução + FPS + taxa + preset + GOP. Destinos com o mesmo perfil compartilham um único encode. |
| **Destino** | Uma saída (protocolo + endereço + credenciais) com um perfil de vídeo e um ou mais mixes/faixas de áudio. |
| **Sessão de encoding** | Uma instância de encoder em execução (vídeo ou áudio). As sessões NVENC são um recurso limitado da GPU. |

## Escopo por fase (decisão de 29/10/2026)

O projeto é entregue em duas fases. Os requisitos da fase 2 continuam sendo **metas**: a arquitetura não pode impedi-los, mas não são implementados agora.

| Fase 1 (agora) | Fase 2 (metas) |
|---|---|
| Áudio **estéreo**: um par selecionado da entrada, **um mix comum** a todos os destinos do programa | ≥16 canais discretos e **mix próprio por destino** (R-AU-1…8) |
| **Keep-alive**: se a entrada sumir, a saída continua na mesma cadência (último frame ou preto + silêncio), para os destinos não caírem | **"Voltamos já"**: imagem configurável, manual/automático, histerese (R-CT-1…6) |
| Entrada SRT | SDI DeckLink, NDI, OMT |
| Destinos RTMP/SRT isolados, filas limitadas, reconexão com backoff | Preview/monitoração no painel |
| Um container por programa; controle central; API (Companion); UI mínima | |
| NVENC quando houver host com GPU (x264 até lá) | |

Na fase 1, os requisitos R-AU-1…8 e R-CT-1…6 abaixo valem como meta. A fase 1 só exige o keep-alive, o estéreo comum e o sincronismo A/V (R-AU-6).

## Funcionais

### Entradas
- R-IN-1: arquitetura extensível de entradas: SRT (prioritária agora), SDI DeckLink (prioritária depois), NDI e OMT.
- R-IN-2: a primeira etapa usa uma fonte sintética + SRT.
- R-IN-3: suportar 1080i59,94 e 1080p59,94 preservando cadência, ordem de campos, timestamps e cor. Toda conversão deve ser explícita e configurável.

### Áudio (requisito central)
- R-AU-1: ≥16 canais discretos de entrada por programa, sem downmix, soma ou conversão automática para surround.
- R-AU-2: preservar a identidade e a ordem dos canais; nomear, selecionar e reordenar.
- R-AU-3: formar pares estéreo; duplicar mono para L e R; somar canais de forma configurável.
- R-AU-4: ganho e mute por contribuição (célula da matriz); mapear entradas para L/R de cada mix.
- R-AU-5: salvar e recuperar mapas e mixagens (config versionada).
- R-AU-6: manter o sincronismo com o vídeo.
- R-AU-7: regras explícitas de ganho e saturação; **sem** compressor, normalização ou limiter, a menos que configurados.
- R-AU-8: cada destino tem sua própria mixagem.

### Encoding e destinos
- R-EN-1: codec, resolução, FPS, bitrate, controle de taxa, preset, GOP etc. configuráveis por perfil.
- R-EN-2: destinos com o mesmo perfil compartilham o vídeo codificado; o áudio é codificado por destino.
- R-DS-1: cada destino tem protocolo, endereço e credenciais próprios; perfil e mix associados; estado, estatísticas e logs próprios.
- R-DS-2: comandos de iniciar, parar e reconectar por destino; recuperação com espera progressiva (backoff).
- R-DS-3: a falha ou lentidão de um destino não bloqueia os outros (filas limitadas, política de descarte definida).
- R-DS-4: SRT carrega 16 canais organizados conforme o formato acordado com o receptor; RTMP começa com um mix estéreo por destino.

### Contingência
- R-CT-1: perda confirmada da entrada → corte direto para uma imagem configurável, mantendo formato e temporização da saída.
- R-CT-2: a detecção usa o estado da entrada **e** a chegada de frames; imagem preta ou silêncio não são prova de falha.
- R-CT-3: tempos de confirmação de falha e de recuperação configuráveis (histerese).
- R-CT-4: acionamento manual e automático; retorno automático ou manual.
- R-CT-5: silêncio durante a contingência (áudio alternativo opcional).
- R-CT-6: a contingência de entrada é independente da falha de destino.

### Operação
- R-OP-1: serviço central gerencia todas as instâncias; API para o Bitfocus Companion; UI web por programa/destino.
- R-OP-2: fechar o navegador não afeta nada; vários navegadores veem o mesmo estado.
- R-OP-3: configurações persistentes, reinício após falha, logs com rotação, proteção das chaves de transmissão.
- R-OP-4: um container por programa, com config/estado/logs separados; GPU compartilhada; acesso à GPU explícito; sem container privilegiado por padrão.

## Fora do escopo inicial
Browser Source/Chromium, texto, transições artísticas, slides/playlists/players, câmera virtual, captura de tela/janela/jogo, chat/login em plataformas, replay buffer, editor de cenas/modo estúdio, scripts Lua/Python. Preview/monitoração no painel fica para uma etapa futura.

## Não funcionais
- Qualidade de encoding comparável a uma configuração equivalente do OBS, **medida** (VMAF/PSNR) e não presumida.
- Funcionamento contínuo (meta: 24 h sem drop nem vazamento de memória nas provas).
- Nenhuma capacidade por GPU é prometida antes de benchmark.

## Hipóteses declaradas
- H1: os receptores SRT aceitam MPEG-TS com múltiplos PIDs de áudio AAC estéreo. Um PID único com 16 canais (PCM SMPTE 302M ou AAC) depende do receptor.
- H2: a amostragem é de 48 kHz em todo o caminho.
- H3: o número final de programas e o hardware ainda serão definidos.
