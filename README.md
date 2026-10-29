# broadcast-multiencoder

Encoder multicanal para Linux: recebe vários **programas de vídeo** independentes (um vídeo + até 16 canais discretos de áudio cada), monta uma **mixagem própria por destino** e transmite simultaneamente para destinos **SRT** e **RTMP**, com contingência de vídeo ("Voltamos já"), um container por programa e controle centralizado.

## Estado atual

**Fase: pesquisa e provas de viabilidade.** Ainda não há aplicação pronta para uso.

| Item | Estado |
|---|---|
| Requisitos consolidados | escrito: [docs/requisitos.md](docs/requisitos.md) |
| Decisão de arquitetura | proposta: [ADR 0001](docs/adr/0001-motor-de-midia.md), aguardando provas |
| Prova 3: fonte sintética + 16 canais (CPU/x264, Docker arm64) | ver [docs/plano.md](docs/plano.md) |
| NVENC / GPU NVIDIA | **pendente**: ainda não há host Linux com NVIDIA |
| Entrada SDI (DeckLink) | planejada; a entrada prioritária agora é SRT |
| Interface web / API | não iniciada (de propósito, só depois das provas) |

O [plano](docs/plano.md) separa os resultados **comprovados** dos **esperados**. Nenhum recurso é declarado pronto sem a validação correspondente.

## Arquitetura (hipótese principal)

Motor de mídia em **GStreamer**, com um processo/container por programa. A libobs foi avaliada e fica como **referência de qualidade**, não como base: ela limita a 6 mixes de até 8 canais com semântica de surround (veja [docs/pesquisa/libobs.md](docs/pesquisa/libobs.md)).

```mermaid
flowchart LR
  IN[Entrada SRT / SDI / NDI / OMT] --> FB{Contingência<br/>fallbackswitch}
  SLATE[Slate 'Voltamos já' + silêncio] --> FB
  FB --> V[Vídeo: conversões explícitas → encoder por perfil]
  FB --> A[Áudio: 16 canais discretos]
  V --> TEE((tee por perfil))
  A --> MX1[Mix destino A] --> D1[RTMP A]
  A --> MX2[Mix destino B] --> D2[RTMP B]
  A --> MX3[16ch / PIDs] --> D3[SRT]
  TEE --> D1 & D2 & D3
```

## Documentação

- [Requisitos e glossário](docs/requisitos.md)
- [Plano por etapas e critérios de aceitação](docs/plano.md)
- [Arquitetura](docs/arquitetura.md) · [ADR 0001: motor de mídia](docs/adr/0001-motor-de-midia.md)
- Pesquisa: [libobs](docs/pesquisa/libobs.md) · [entradas](docs/pesquisa/entradas.md) · [NVENC e Docker](docs/pesquisa/nvenc-docker.md) · [licenças](docs/pesquisa/licencas.md)
- [Matriz de áudio](docs/matriz-de-audio.md) · [Saídas SRT/RTMP](docs/saidas-srt-rtmp.md) · [Contingência](docs/contingencia.md)
- [Riscos e pendências](docs/riscos.md)

## Segurança

Chaves RTMP, passphrases SRT e qualquer `.env` **nunca** são versionados. Use [`.env.example`](.env.example) como modelo (só valores fictícios).

## Versionamento

SemVer. A primeira versão (`v0.1.0`) só sai quando a primeira prova funcional estiver validada. Veja o [CHANGELOG](CHANGELOG.md).
