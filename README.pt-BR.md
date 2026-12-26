> [English](README.md) | **Português**

<img src="docs/images/cover.pt-BR.svg" width="100%" alt="broadcast-multiencoder: várias entradas, muitos canais de áudio, várias saídas. Encoder ao vivo de código aberto para Linux, em Rust e GStreamer, feito com IA.">

[![CI](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml/badge.svg)](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml)
[![Licença](https://img.shields.io/badge/licen%C3%A7a-GPL--2.0--or--later-blue)](LICENSE)
![Status](https://img.shields.io/badge/status-pr%C3%A9--lan%C3%A7amento-orange)

Um encoder ao vivo para servidores Linux, escrito em Rust sobre o [GStreamer](https://gstreamer.freedesktop.org/). Ele recebe vários programas, trata cada canal de áudio separadamente e envia cada programa para vários destinos, tudo controlado por uma API.

| Feito para ter | O que isso significa hoje |
|---|---|
| **Estabilidade** | 27 h de teste com 162 falhas provocadas, e as 162 recuperadas. Uma entrada ou um destino pode falhar sem derrubar o programa |
| **Capilaridade** | Cada programa alimenta vários destinos SRT e RTMP. Cada um tem a própria conexão e a própria mixagem de áudio |
| **Escalabilidade** | Um container por programa. 8 programas em 1080p59.94 testados juntos em uma RTX 4070 Ti |
| **Áudio** | Até 64 canais discretos por programa no engine, 8 nos testes longos. A meta são 16, comprovados por dias em SDI de verdade |
| **Controle** | [API HTTP e WebSocket](docs/api.md): inicia, para e reconecta destinos, muda ganhos, delays e o mapa de áudio no ar. Métricas para o Prometheus |

> [!WARNING]
> **Pré-lançamento.** Ainda não foi ao ar. Use ao lado do seu encoder atual, não no lugar dele. [O que falta](docs/roadmap.md).

## Por que ele existe

OBS, vMix e outros softwares deixam muito a desejar quando o trabalho é codificar vários programas, sem ninguém olhando, por dias: muitos canais de áudio discretos, vários destinos independentes, um servidor Linux sem tela e controle profundo por fora. Eles foram feitos para produzir um programa, e isso fazem bem. Este projeto quer ser o encoder que vem depois deles, aberto a todos.

## Feito com IA, às claras

Este projeto foi feito com IA, e não escondemos isso. A IA permitiu que alguém que trabalha com transmissão ao vivo, e sabe o que falta nela, transformasse essa necessidade em software que funciona. Ela não substitui engenheiros experientes. Por isso os [testes](tests), as [medições](docs/measurements.md) e as [limitações](docs/roadmap.md) estão todos aqui para você conferir.

**Se você é um desenvolvedor experiente, é aqui que você faz a diferença.** Revise o código, questione as decisões, quebre, melhore. Quem trabalha com transmissão ao vivo ou tem equipamento para testar ajuda tanto quanto. Abra uma [issue](https://github.com/otisrib64/broadcast-multiencoder/issues) ou escreva para **[otisrib64@gmail.com](mailto:otisrib64@gmail.com)**, em português ou inglês.

## Aonde queremos chegar

São metas grandes, de propósito. Nada da coluna da direita existe ainda, e nada tem data.

| | Hoje | O sonho |
|---|---|---|
| **Entradas de vídeo** | Uma entrada SRT por programa, com 8 programas testados em um servidor | 8 a 16 entradas por servidor, misturando SDI, SRT, NDI, OMT e ST 2110 |
| **Áudio** | Até 64 canais por programa no engine, 8 nos testes longos | 16 canais por programa, comprovados por dias em SDI de verdade |
| **Processamento** | Uma GPU | Várias GPUs, com os programas distribuídos entre elas e transferidos quando uma falhar |
| **Saídas** | SRT e RTMP | Também NDI, OMT e ST 2110 |
| **Rede** | A que o sistema oferecer | Várias placas de rede: mídia separada do controle, e dois caminhos para o mesmo sinal |
| **Operação** | API HTTP e métricas | Um dashboard organizado, com preview, medidores de áudio e alarmes de todos os programas |
| **Imagem** | 1080p, SDR, 4:2:0 | 4K, HDR, 4:2:2 e 1080i nativo |

Uma dessas é a sua especialidade? [Venha ajudar](#como-ajudar). O que vem primeiro está nos [próximos passos](docs/roadmap.md).

## Teste em casa

Você só precisa do Docker com Compose. Não precisa de GPU, câmera nem conta em plataforma: o demo traz uma câmera de teste e um servidor local.

```bash
git clone https://github.com/otisrib64/broadcast-multiencoder.git
cd broadcast-multiencoder
docker compose -f docker/compose.demo.yml up --build -d
```

A primeira compilação leva vários minutos. Depois, abra as duas transmissões. A imagem é a mesma, codificada uma vez só, e o som é diferente:

- http://localhost:8888/live/portuguese
- http://localhost:8888/live/english

Agora desligue a câmera e ligue de novo:

```bash
docker compose -f docker/compose.demo.yml stop camera
docker compose -f docker/compose.demo.yml start camera
```

A tela de espera entra cerca de um segundo depois, e os players não desconectam. Para encerrar: `docker compose -f docker/compose.demo.yml down`.

## Como funciona

```mermaid
flowchart LR
  CAM[SRT sender] --> IN
  subgraph engine [One container per program]
    IN[Input pipeline<br/>thrown away with each connection] --> PGM[Program<br/>live or slate, never stops]
    PGM --> ENC[One video encode<br/>one audio mix per destination]
    ENC --> A[RTMP pipeline]
    ENC --> B[RTMP pipeline]
    ENC --> C[SRT pipeline]
  end
  A --> YT[Platform A]
  B --> TW[Platform B]
  C --> RX[SRT receiver]
  CTL[Control API] <--> PGM
```

| Quando isto acontece | O público recebe |
|---|---|
| Quem envia o sinal cai ou congela | A tela de espera, depois do tempo que você definir, e o ao vivo de volta quando a entrada estabilizar |
| Um destino cai | Nada muda nos outros. Ele reconecta sozinho, começando em um keyframe |
| Um destino está lento demais | Um salto até o próximo keyframe, em vez de imagem quebrada |
| O relógio de quem envia está desviando | O áudio é reamostrado e a imagem desliza um quadro por vez |
| O serviço de controle para | Nada muda. Os programas não dependem dele |

[Arquitetura](docs/architecture.md) · [Contingência](docs/contingency.md) · [Saídas](docs/outputs-srt-rtmp.md) (documentação em inglês)

## Mesmo vídeo, áudio diferente

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/audio-matrix-dark.svg">
  <img src="docs/images/audio-matrix-light.svg" alt="Oito canais do programa alimentando três destinos, cada um com seu mix">
</picture>

Todos os destinos recebem o mesmo vídeo. O áudio pode ser mixado em estéreo ou seguir em canais separados. Os canais são discretos: têm número e nome, e nunca são tratados como surround. Os ganhos mudam no ar, sem estalo. [Matriz de áudio](docs/audio-matrix.md)

## Testado na base da pancada

Quatro programas rodaram por 27 h em uma RTX 4070 Ti. Dois sinais de entrada tinham o relógio errado de propósito. Em outro programa, a entrada ou o servidor RTMP era derrubado ou congelado a cada 10 minutos.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/soak-sync-dark.svg">
  <img src="docs/images/soak-sync-light.svg" alt="Sincronia de áudio e vídeo de quatro engines em 27 horas: todas as medidas entre -17,3 e +8,1 ms">
</picture>

| Medida | Resultado |
|---|---|
| Quadros perdidos por atraso ou fila cheia | 0. Para seguir uma entrada com o relógio 100 ppm errado, um quadro é pulado ou repetido a cada 167 s, mais ou menos |
| Falhas recuperadas | 162 de 162. Nova entrada no ar em 3,7–4,8 s, RTMP de volta em 0,5–0,7 s |
| Programas ao mesmo tempo | 8 em 1080p59.94, com cerca de 0,25 núcleo de CPU cada |
| Latência, da entrada à saída decodificada | 0,72 s, dos quais 0,32 s são janelas do SRT |
| Qualidade de imagem contra NVENC configurado como no OBS | Empate |

O CI repete os testes de falha a cada mudança, na própria imagem de produção. [Todas as medições](docs/measurements.md)

## Serve para você?

| | OBS Studio | Este projeto |
|---|---|---|
| Cenas, overlays, captura de tela | **Sim** | Não: ele entra depois do seu switcher ou do OBS |
| Roda sem monitor, um container por programa | Precisa de sessão gráfica | **Sim** |
| Áudio | 6 mixes, até 7.1 | **Até 64 canais discretos, um mix por destino** |
| Entrada | Quase tudo | Só SRT. SDI está nos [planos](docs/roadmap.md) |
| Controle | Janela própria, WebSocket | HTTP, WebSocket e Prometheus. Ainda sem tela |
| Maturidade | **Anos no ar** | Pré-lançamento |

## Rode o seu programa

1. Baixe a imagem: `docker pull ghcr.io/otisrib64/broadcast-multiencoder:0.2.0`, ou [compile a sua](#desenvolvimento).
2. Escreva o arquivo do programa. O [`program-4x-8ch-cbr.yaml`](config/examples/program-4x-8ch-cbr.yaml) combina com o arquivo do Compose abaixo. [Todos os campos](docs/configuration.md)
3. Coloque endereços e chaves no `.env`, a partir do [`.env.example`](.env.example). Eles nunca vão no arquivo do programa.
4. Parta do [`docker/compose.example.yml`](docker/compose.example.yml): quatro programas em uma GPU e a [API de controle](docs/api.md).

Para ligar OBS, vMix, YouTube ou um receptor de hardware: [o que preencher em cada lado](docs/connecting.md) (em inglês).

Se for usar um servidor com GPU, leia antes o [guia de hardware](docs/hardware.md). Ele explica por que uma entrada 1080i sai em 1080p.

## Desenvolvimento

Você precisa do Rust estável e dos pacotes de desenvolvimento do GStreamer, versão 1.24 ou mais nova.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pytest -q tests                      # precisa do numpy
```

Os testes de ponta a ponta usam SRT, RTMP e falhas de verdade. Eles rodam na imagem de testes:

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .
docker run --rm broadcast-multiencoder:qa python3 tests/e2e/run.py --encoder x264
```

| Pasta | Conteúdo |
|---|---|
| `crates/engine` | O engine de mídia, `bme-engine` |
| `crates/control` | A API de controle, `bme-control` |
| `crates/core`, `crates/service` | Configuração e tipos comuns; token e logs |
| `tests/` | Analisadores de mídia e testes de ponta a ponta |
| `bench/` | Ferramentas para qualificar um servidor |
| `docs/` | [Toda a documentação](docs/README.md) |

## Como ajudar

O que mais ajuda é um relato de equipamento que não temos: outras placas NVIDIA, encoders e receptores SRT de verdade, redes ruins. Para isso você não precisa programar, e pode escrever em português. [Como contribuir](CONTRIBUTING.md) · [Relatar uma vulnerabilidade](SECURITY.md)

## Licença

[GPL-2.0-or-later](LICENSE). Use para o que quiser, inclusive trabalho pago. Se distribuir uma versão modificada, compartilhe o código dela sob a mesma licença. A imagem de produção não contém codec GPL nem SDK proprietário: [componentes de terceiros](THIRD_PARTY_NOTICES.md).
