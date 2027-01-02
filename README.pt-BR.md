> [English](README.md) | **Português**

<img src="docs/images/cover.pt-BR.svg" width="100%" alt="broadcast-multiencoder: várias entradas, muitos canais de áudio, várias saídas. Encoder ao vivo de código aberto para Linux, em Rust e GStreamer, feito com IA.">

[![CI](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml/badge.svg)](https://github.com/otisrib64/broadcast-multiencoder/actions/workflows/ci.yml)
[![Licença](https://img.shields.io/badge/licen%C3%A7a-GPL--2.0--or--later-blue)](LICENSE)
![Status](https://img.shields.io/badge/status-pr%C3%A9--lan%C3%A7amento-orange)

**Receba vários programas, trate cada canal de áudio separadamente e distribua o sinal para vários destinos. Controle tudo por API em um servidor Linux sem monitor.**

O encoder é escrito em Rust com [GStreamer](https://gstreamer.freedesktop.org/). Cada programa roda no próprio container.

| Objetivo | Resultados até agora |
|---|---|
| **Estabilidade** | Dois testes longos, de 27 h e de 9 h 43 min: 278 falhas provocadas, 278 recuperadas. Quando uma entrada ou um destino falha, o programa continua |
| **Capilaridade** | Um programa alimenta vários destinos SRT e RTMP, cada um com a própria conexão e a própria mixagem de áudio |
| **Escalabilidade** | Precisa de mais um programa? Inicie outro container. Com [o preset ou codec certo](docs/measurements.md#how-many-fit-on-one-rtx-4070-ti), 8 programas em 1080p59.94 rodaram juntos em uma RTX 4070 Ti |
| **Áudio** | Até 64 canais discretos por programa, 8 nos testes longos. A meta é testar 16 canais por vários dias com sinal SDI real |
| **Controle** | Destinos, ganhos, delays e mapa de áudio mudam no ar, por uma [API HTTP e WebSocket](docs/api.md). Alarmes, eventos ao vivo e métricas para o Prometheus |

> [!WARNING]
> **Pré-lançamento.** Ainda não foi ao ar. Use ao lado do seu encoder atual, não no lugar dele. [O que falta](docs/roadmap.md).

[Teste em casa](#teste-em-casa) · [Rode o seu programa](#rode-o-seu-programa) · [Documentação em inglês](docs/README.md) · [Desenvolvimento](#desenvolvimento)

## O que vem na próxima versão

<img src="docs/images/cpu.pt-BR.svg" width="100%" alt="Núcleos de CPU usados por um programa, versão 0.3.1 e próxima versão. A mesma mixagem em todos os destinos: 4 destinos, 2,0 e 0,5; 8, 3,1 e 0,6; 16, 5,6 e 0,8; 32, 11,1 e 1,3. Uma mixagem diferente em cada destino: 4 destinos, 2,1 e 1,1; 8, 3,1 e 1,9; 16, 5,4 e 3,3; 32, 10,8 e 6,2.">

Medido em um Ryzen 7 2700X, com um vídeo em 1080p59.94 e oito faixas AAC estéreo por destino. A imagem e a codificação do som são as mesmas de antes. [Como foi medido](docs/measurements.md#less-cpu-in-the-next-version) (em inglês)

- **Destinos com a mesma mixagem dividem uma só codificação de áudio.** Antes, cada um pagava pela sua.
- **A imagem fica na placa de vídeo** do decoder ao encoder, mesmo quando é desentrelaçada ou reduzida.
- **Cada codificação em AAC custa menos** na imagem de produção, em processadores com AVX2 e FMA.

Isso já está no código, mas ainda não em uma imagem publicada. Para testar, [compile a imagem](#desenvolvimento).

<img src="docs/images/night.pt-BR.svg" width="100%" alt="Uma noite da próxima versão: cinco programas por 9 h 43 min em uma RTX 4070 Ti. 116 falhas provocadas no primeiro programa, 116 recuperadas. 5428 gravações de um minuto, todas boas. Nenhum quadro de entrada perdido nos outros quatro programas. 61% do encoder da placa em uso.">

A imagem de produção fez este teste em 2 de janeiro de 2027. Quem enviava e quem recebia o sinal eram programas, na mesma máquina. Ao lado dos cinco programas, 1603 de 1605 testes curtos passaram. [O que houve nos outros dois, e tudo o que foi testado](docs/measurements.md#the-night) (em inglês)

## O que há de novo na 0.3.1 e na 0.3.0

- **Imagem mais nítida em 720p**: 2 pontos de VMAF a mais, agora a cerca de 1 ponto do OBS ou menos.
- **Uma API pronta para o seu próprio dashboard**, com um [guia](docs/dashboard.md) e [exemplos que funcionam](examples/api/README.md) (em inglês). Alarmes e eventos dizem o que está errado agora e o que aconteceu enquanto ninguém olhava.
- **O que o operador para continua fora do ar**, mesmo depois de uma queda do programa ou da energia, até alguém iniciar de novo.
- **Quando a entrada falha**, a última imagem fica no ar e o som que ainda chega continua. A cartela é opcional.
- **H.265 e AV1 por Enhanced RTMP**, e qualquer canal em qualquer posição de qualquer destino, no ar.

[Lista completa de mudanças](CHANGELOG.md) (em inglês) · [Baixar a 0.3.1](https://github.com/otisrib64/broadcast-multiencoder/releases/tag/v0.3.1) · Atualize o `bme-control` primeiro, depois os engines.

## Qualidade de imagem, ao lado do OBS

| VMAF, este projeto / OBS | H.264 | H.265 | AV1 |
|---|---|---|---|
| 1080p59.94 a 6 Mbps | 80,2 / 80,1 | 81,2 / 81,4 | 82,2 / 82,3 |
| 720p59.94 a 3 Mbps | 70,5 / 71,1 | 71,4 / 72,1 | 72,7 / 73,4 |

A comparação com o [OBS Studio](https://obsproject.com) 33.0.3 usou uma RTX 4070 Ti e o [VMAF](https://github.com/Netflix/vmaf), a métrica de qualidade de código aberto da Netflix. Os testes são de dezembro de 2026, com a 0.3.0 e, em 720p, com o filtro da 0.3.1. [Gráfico, método e taxas mais baixas](docs/measurements.md#picture-quality-next-to-obs) (em inglês)

### Veja com os seus olhos

AV1, ampliado sem suavização. **720p a 3 Mbps:** repare no escudo da camiseta. Este projeto fica perto do OBS.

<a href="docs/picture-comparison.md"><img src="docs/images/comparison/fans-720-face.webp" width="100%" alt="Rosto e camiseta com escudo, ampliados: original, este projeto e OBS, em 720p a 3 Mbps"></a>

**1080p a 6 Mbps:** empate.

<a href="docs/picture-comparison.md"><img src="docs/images/comparison/fans-1080-face.webp" width="100%" alt="O mesmo rosto e a mesma camiseta, ampliados: original, este projeto e OBS, em 1080p a 6 Mbps"></a>

[Mais cenas, imagens em tamanho real e a nota de cada cena](docs/picture-comparison.md) (em inglês)

<sub>Imagens: "World Cup", © James Leslie Skinner, [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)</sub>

O projeto está sempre mudando, e os números vão mudar junto. Ficou com alguma dúvida sobre eles? [Entre em contato](#como-ajudar). Fez os seus próprios testes? [Mande os seus números](https://github.com/otisrib64/broadcast-multiencoder/issues/new?template=hardware.yml): eles ajudam o projeto, seja qual for o resultado.

## Por que ele existe

A transmissão ao vivo já não cabe em uma imagem e um par estéreo. O mesmo programa sai em vários idiomas, para várias plataformas, por horas ou dias. Ninguém deveria precisar ficar vigiando o encoder.

Para esse trabalho, OBS, vMix e outros softwares deixam muito a desejar. Eles são bons para produzir o programa, mas são aplicativos de desktop, feitos para alguém na frente da tela. Falta a peça que vem depois deles: um servidor que recebe o programa pronto, codifica, entrega em todos os lugares e segue funcionando quando algo falha.

Os encoders profissionais em hardware, como Blackmagic Web Presenter, AJA BRIDGE LIVE, Haivision Makito e Kiloview, ocupam esse lugar. Mas costumam ser caros, fora da realidade de muitas produções, limitados em protocolos e em quantos destinos alimentam, e às vezes defasados.

Este projeto tenta pegar o melhor dos dois mundos: a liberdade do software e a confiabilidade de um equipamento dedicado. Ele nunca será tão estável quanto um encoder em hardware baseado em FPGA. Mas pode tentar chegar perto, por um preço bem mais baixo. E, se o preço for baixo o bastante, dá para ter o melhor backup que existe: **sempre duas unidades**.

É isso que estamos construindo, aberto a todos, e só chegamos lá com a comunidade. Se você conhece GStreamer ou Rust, trabalha com transmissão ao vivo ou tem equipamento para testar, [venha ajudar](#como-ajudar).

## Aonde queremos chegar

A prioridade é qualificar **quatro ou oito programas SDI independentes**, cada um com 16 canais de áudio. Com oito programas e um perfil de vídeo por programa, a meta é distribuir oito encodes para 16, 24 ou 32 destinos. O consumo de CPU varia com as trilhas AAC de cada destino.

Os testes de 27 horas usaram quatro programas SRT com oito canais cada. A captura DeckLink é experimental. O [piloto de 16 canais](docs/measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) apresentou perdas em 1080p59.94. A [conversão universal de vídeo](docs/video-roadmap.md) orienta a arquitetura de longo prazo.

O que vem primeiro está nos [próximos passos](docs/roadmap.md).

## Teste em casa

Você só precisa do Docker com Compose. Não precisa de GPU, câmera nem conta em plataforma: o demo traz uma câmera de teste e um servidor local.

```bash
git clone https://github.com/otisrib64/broadcast-multiencoder.git
cd broadcast-multiencoder
docker compose -f docker/compose.demo.yml up --build -d
```

A primeira compilação leva vários minutos. O serviço `server` (MediaMTX) entrega as duas saídas RTMP por HTTP em `http://localhost:8888/live/...`. Abra as duas transmissões e ouça uma de cada vez. O encoder codifica o vídeo uma vez para as duas transmissões. A [configuração da demonstração](config/examples/demo.yaml) mistura um pulso diferente em cada faixa de áudio.

- http://localhost:8888/live/portuguese — pulso lento
- http://localhost:8888/live/english — pulso rápido

Desligue a câmera simulada.

```bash
docker compose -f docker/compose.demo.yml stop camera
```

Aguarde cerca de um segundo até aparecer a cartela e o som ficar mudo. Os dois players continuam conectados. Ligue a câmera de novo para retomar a transmissão ao vivo com áudio.

```bash
docker compose -f docker/compose.demo.yml start camera
```

Quando terminar, execute `docker compose -f docker/compose.demo.yml down`.

## Como funciona

```mermaid
flowchart LR
  CAM[Fonte SRT] --> IN
  subgraph engine [Um container por programa]
    IN[Entrada<br/>recriada a cada conexão] --> PGM[Programa contínuo<br/>ao vivo, quadro congelado ou cartela]
    PGM --> ENC[Vídeo codificado uma vez<br/>uma mixagem de áudio por destino]
    ENC --> A[Saída RTMP]
    ENC --> B[Saída RTMP]
    ENC --> C[Saída SRT]
  end
  A --> YT[Plataforma A]
  B --> TW[Plataforma B]
  C --> RX[Receptor SRT]
  CTL[API de controle] <--> PGM
```

| Quando isto acontece | O público recebe |
|---|---|
| Quem envia o sinal cai ou congela | Por padrão, o último quadro fica no ar e o áudio disponível continua. A demonstração usa cartela e silêncio |
| Um destino cai | Nada muda nos outros. Ele reconecta sozinho, começando em um keyframe |
| Um destino está lento demais | Um salto até o próximo keyframe, em vez de imagem quebrada |
| O relógio da fonte adianta ou atrasa | O encoder reamostra o áudio e pula ou repete um quadro por vez |
| O serviço de controle para | Nada muda. Os programas não dependem dele |

[Arquitetura](docs/architecture.md) · [Contingência](docs/contingency.md) · [Saídas](docs/outputs-srt-rtmp.md)

## Mesmo vídeo, áudio diferente

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/audio-matrix-dark.svg">
  <img src="docs/images/audio-matrix-light.svg" alt="Oito canais do programa alimentando três destinos, cada um com seu mix">
</picture>

Destinos com o mesmo perfil compartilham o vídeo codificado. O áudio pode ser mixado em estéreo ou seguir em canais separados. Os canais são discretos: têm número e nome, e nunca são tratados como surround. Os ganhos mudam no ar, sem estalo. [Matriz de áudio](docs/audio-matrix.md)

## Testado na base da pancada

O teste mais longo até agora foi em 24 e 25 de dezembro de 2026, com o código da 0.2.0: quatro programas rodaram por 27 h em uma RTX 4070 Ti. Dois sinais de entrada tinham o relógio errado de propósito. Em outro programa, a entrada ou o servidor RTMP era derrubado ou congelado a cada 10 minutos.

| Medida | Resultado |
|---|---|
| Quadros perdidos por atraso ou fila cheia | 0. Para seguir uma entrada com o relógio 100 ppm errado, um quadro é pulado ou repetido a cada 167 s, mais ou menos |
| Falhas recuperadas | 162 de 162, e 116 de 116 na próxima versão. Nova entrada no ar em 3,7–4,8 s, RTMP de volta em 0,5–0,7 s |
| Programas ao mesmo tempo | 8 em 1080p59.94, com cerca de 0,25 núcleo de CPU cada |
| Latência, da entrada à saída decodificada | 0,72 s, dos quais 0,32 s são janelas do SRT |
| Qualidade de imagem em relação ao OBS Studio | [Empate em 1080p, cerca de 1 ponto de VMAF atrás ou menos em 720p](docs/measurements.md#picture-quality-next-to-obs) |

O CI repete os testes de falha a cada mudança, na própria imagem de produção. [Todas as medições](docs/measurements.md)

## Serve para você?

| | OBS Studio | Este projeto |
|---|---|---|
| Cenas, overlays, captura de tela | **Sim** | Não: ele entra depois do seu switcher ou do OBS |
| Roda sem monitor, um container por programa | Precisa de sessão gráfica | **Sim** |
| Áudio | 6 mixes, até 7.1 | **Até 64 canais discretos, um mix por destino** |
| Entrada | Quase tudo | SRT e [SDI experimental](docs/hardware.md#decklink-qualification) |
| Controle | Janela própria, WebSocket | HTTP, WebSocket e Prometheus. Ainda sem tela |
| Maturidade | **Anos no ar** | Pré-lançamento |

## Rode o seu programa

1. Baixe a imagem: `docker pull ghcr.io/otisrib64/broadcast-multiencoder:0.3.1`, ou [compile a sua](#desenvolvimento).
2. O [exemplo do Compose](docker/compose.example.yml) roda quatro programas em uma GPU. Copie o [arquivo de exemplo](config/examples/program-4x-8ch-cbr.yaml) para `docker/programs/pgm1/config.yaml` até `docker/programs/pgm4/config.yaml`. Em cada cópia, ajuste o número em `pgm1` e no prefixo `PGM1_` das variáveis. [Guia de configuração](docs/configuration.md)
3. Copie [`.env.example`](.env.example) para `.env` e preencha os endereços e as chaves nesse arquivo. Use uma senha diferente para a entrada SRT de cada programa.

Com o exemplo em execução, a [API de controle](docs/api.md) atende em `127.0.0.1:8080`. As quatro entradas SRT usam as portas UDP de 9001 a 9004.

Para ligar OBS, vMix, YouTube ou um receptor de hardware: [o que preencher em cada lado](docs/connecting.md).

Se for usar um servidor com GPU, leia antes o [guia de hardware](docs/hardware.md). Ele explica por que uma entrada 1080i sai em 1080p.

## Desenvolvimento

Você precisa do Rust estável (o CI fixa a versão `1.100.1`) e dos pacotes de desenvolvimento do GStreamer, versão 1.24 ou mais nova. Veja o [guia de desenvolvimento em inglês](docs/development.md) para preparação, opções de linha de comando e como estender testes, configuração ou alarmes.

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
| `crates/engine` | [Veja o caminho do sinal no `bme-engine`](docs/architecture.md#inside-the-engine) |
| `crates/control` | A API de controle, `bme-control` |
| `crates/core`, `crates/service` | Configuração e tipos comuns; token e logs |
| `tests/` | Analisadores de mídia e testes de ponta a ponta |
| `bench/` | Ferramentas para qualificar um servidor |
| `docs/` | [Toda a documentação](docs/README.md) |

## Como ajudar

O que mais ajuda é um relato de equipamento que não temos: outras placas NVIDIA, encoders e receptores SRT de verdade, redes ruins. Para isso você não precisa programar, e pode escrever em português. [Como contribuir](CONTRIBUTING.md) · [Relatar uma vulnerabilidade](SECURITY.md)

Desenvolvedores experientes são muito bem-vindos: revisem o código, questionem as decisões, quebrem. O projeto foi desenvolvido com a ajuda de IA, então um olhar humano atento vale muito aqui. Os [testes](tests) e as [medições](docs/measurements.md) estão abertos para vocês conferirem.

Abra uma [issue](https://github.com/otisrib64/broadcast-multiencoder/issues) ou escreva para [otisrib64@gmail.com](mailto:otisrib64@gmail.com), em português ou inglês.

## Licença

[GPL-2.0-or-later](LICENSE). Use para o que quiser, inclusive trabalho pago. Se distribuir uma versão modificada, compartilhe o código dela sob a mesma licença. A imagem de produção não contém codec GPL nem SDK proprietário: [componentes de terceiros](THIRD_PARTY_NOTICES.md).
