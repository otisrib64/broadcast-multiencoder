# Arquitetura

> Proposta, condicionada ao [ADR 0001](adr/0001-motor-de-midia.md). Os itens marcados *[E]* ainda não foram provados.

## Componentes

```mermaid
flowchart TB
  subgraph host[Host Linux + GPU NVIDIA]
    CTRL[controle<br/>API REST + WebSocket + UI web]
    subgraph p1[container: programa 1]
      E1[motor GStreamer]
    end
    subgraph p2[container: programa 2]
      E2[motor GStreamer]
    end
    MTX[(MediaMTX opcional)]
  end
  COMP[Bitfocus Companion] -->|HTTP| CTRL
  BROWSER[Navegadores] -->|HTTP/WS| CTRL
  CTRL -->|Docker API: start/stop/restart| p1 & p2
  CTRL <-->|API local do motor: estado, comandos| E1 & E2
  E1 & E2 -->|SRT/RTMP| DEST[Destinos externos]
  E1 -.->|opcional| MTX
```

- **Motor (um por programa):** um processo, um pipeline GStreamer, uma config, um diretório de estado e um de logs. Expõe uma API local mínima: estado, contadores, comandos de destino e de contingência. Não guarda estado de UI.
- **Controle:** a fonte da verdade das configurações (arquivos YAML versionados por programa + segredos no `.env`/secrets). Sobe e derruba containers, agrega o estado e o publica por WebSocket a todos os navegadores. Fechar o navegador não afeta nada.
- **MediaMTX:** opcional, em outro container ou máquina. O motor transmite direto aos destinos.

## Pipeline de um programa

```mermaid
flowchart LR
  SRC[entrada] --> DMX[demux/decode]
  DMX --> VS[fallbackswitch vídeo]
  SLATE[slate 'Voltamos já'] --> VS
  DMX --> AS[fallbackswitch áudio<br/>16ch discretos]
  SIL[silêncio 16ch] --> AS
  VS --> CONV[conversões explícitas<br/>scale/deinterlace/cor se configurado]
  CONV --> VENC1[encoder perfil A] --> TA((tee A))
  CONV --> VENC2[encoder perfil B] --> TB((tee B))
  AS --> AT((tee áudio 16ch))
  AT --> M1[matriz destino 1] --> AE1[AAC] --> MUX1[flvmux] --> Q1[queue limitada] --> RTMP1
  TA --> MUX1
  AT --> M2[matriz destino 2] --> AE2[AAC] --> MUX2[flvmux] --> Q2[queue limitada] --> RTMP2
  TA --> MUX2
  AT --> M3[8 pares] --> AE3[8×AAC] --> MUX3[mpegtsmux] --> Q3[queue limitada] --> SRT
  TB --> MUX3
```

## Destinos e congestionamento [E]

- Cada destino é um bin com `queue max-size-time` (ex.: 2 s) e `leaky=downstream`: se o destino travar, os pacotes mais antigos são descartados e contados. Os outros ramos do `tee` não bloqueiam.
- Ao detectar erro no sink (EOS/erro de conexão), só o bin daquele destino é desligado (pad do `tee` bloqueado e removido) e recriado com **backoff exponencial** (1, 2, 4… até 30 s, com jitter). Estados: `parado → conectando → transmitindo → reconectando(n) → falhou`.
- Ao reconectar, o destino espera o próximo keyframe antes de enviar vídeo.

## Relógio e sincronismo [E]

- Um relógio por pipeline. No SDI é o relógio da DeckLink; no SRT, o do sistema com timestamps de entrada mapeados (`do-timestamp`/`pts` do TS).
- Áudio e vídeo chegam ao mux com PTS do mesmo relógio. A matriz de áudio não altera timestamps.
- A contingência (`fallbackswitch`) mantém a cadência da saída gerando frames do slate no mesmo framerate.

## Configuração (formato versionado)

Veja [`config/examples/programa-exemplo.yaml`](../config/examples/programa-exemplo.yaml). `config_version` é incrementado a cada mudança incompatível, com uma migração documentada no CHANGELOG.

## Futuro (fora do escopo inicial)

- Preview de um programa por vez no painel: um ramo extra do `tee` pré-encoder, com encoder de baixa resolução ligado sob demanda, sem reiniciar o pipeline.
