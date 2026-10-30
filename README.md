# broadcast-multiencoder

Encoder multicanal para Linux: recebe vários **programas de vídeo** independentes (um vídeo + até 16 canais discretos de áudio cada), monta uma **mixagem própria por destino** e transmite simultaneamente para destinos **SRT** e **RTMP**, com contingência de vídeo ("Voltamos já"), um container por programa e controle centralizado.

## Estado atual

**Fase: pesquisa e provas de viabilidade.** Ainda não há aplicação pronta para uso.

| Item | Estado |
|---|---|
| Requisitos consolidados | escrito: [docs/requisitos.md](docs/requisitos.md) |
| Decisão de arquitetura | proposta: [ADR 0001](docs/adr/0001-motor-de-midia.md), aguardando provas |
| Prova 3: fonte sintética + 16 canais (CPU/x264, Docker arm64) | ✅ comprovado: [docs/plano.md](docs/plano.md) |
| Prova 4: entrada SRT 16 canais | 🟨 identidade ✅; sync absoluto (+22 ms) e 1080i pendentes |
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

## Próximos passos

1. **Fechar a etapa 4:** compensar o priming do AAC (+22 ms) no PTS do áudio após o encoder; em 1080i, corrigir a cadência nominal e o flash de teste.
2. **Etapa 5:** um programa → 2 RTMP (MediaMTX local) com mixagens diferentes; regra de saturação testada.
3. **Etapa 6:** SRT com 16 canais (8 PIDs AAC estéreo + alternativas), testado no receptor real.
4. **Etapas 7–8:** dois programas em containers simultâneos; contingência por corte (`fallbackswitch`); falha isolada de destino com reconexão.
5. **`v0.1.0` (pré-release)** quando as etapas 3–5 estiverem validadas em CPU.
6. **Etapa 9:** serviço de controle, API para o Companion, UI web mínima.
7. **Etapas 3N–8N e 10 (exigem hardware):** NVENC, benchmark de sessões, VMAF vs. OBS, teste de 24 h.

### Decisões pendentes (dono do projeto)

| Decisão | Bloqueia |
|---|---|
| Host Linux com GPU NVIDIA (GeForce: limite de 8 sessões NVENC por sistema; profissional: sem limite artificial) | NVENC e a release final |
| Receptor SRT real dos 16 canais | Aceite da etapa 6 |
| Modelo da placa DeckLink | Entrada SDI |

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
