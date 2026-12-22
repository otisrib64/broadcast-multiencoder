# broadcast-multiencoder

Multichannel broadcast encoder for Linux: ingests multiple independent **video programs** (one video stream + up to 16 discrete audio channels each), builds a **custom mix per destination**, and streams simultaneously to **SRT** and **RTMP** destinations, with video contingency ("Be Right Back" slate), one container per program, and centralized control.

## Current status

**Current version: `v0.1.0` (pre-release, CPU only).** Feasibility proofs have been validated; there is no production-ready application yet.

| Item | Status |
|---|---|
| Consolidated requirements | written: [docs/requirements.md](docs/requirements.md) |
| Architecture decision | proposed: [ADR 0001](docs/adr/0001-media-engine.md), pending hardware validation |
| Stage 3 proof: synthetic source + 16 channels (CPU/x264, Docker arm64) | ✅ proven: [docs/plan.md](docs/plan.md) |
| Stage 4 proof: SRT input with A/V sync | ✅ proven on CPU (1080p and 1080i): sync < 0.5 frame |
| Stage 5 proof: single encode → 2 RTMP + 1 SRT | ✅ proven on CPU: 100% identical video packets across all destinations |
| Stage 6 proof: isolated destinations with reconnection | ✅ proven on CPU: one destination drops, recovers, and freezes; others lose zero frames |
| NVENC / NVIDIA GPU | **pending**: no Linux host with an NVIDIA GPU yet |
| SDI input (DeckLink) | planned; current input priority is SRT |
| Web UI / API | not started (intentionally deferred until after proofs) |

The [development plan](docs/plan.md) clearly separates **proven** results from **expected** ones. No feature is declared ready without its corresponding validation.

## Architecture (primary hypothesis)

Media engine built on **GStreamer**, running one process/container per program. `libobs` was evaluated and kept as a **quality reference** rather than the foundation: it is limited to 6 mixes of up to 8 channels with surround-sound speaker semantics (see [docs/research/libobs.md](docs/research/libobs.md)).

```mermaid
flowchart LR
  IN[SRT / SDI / NDI / OMT Input] --> FB{Contingency<br/>fallbackswitch}
  SLATE['Be Right Back' slate + silence] --> FB
  FB --> V[Video: explicit conversions → encoder per profile]
  FB --> A[Audio: 16 discrete channels]
  V --> TEE((tee per profile))
  A --> MX1[Destination A mix] --> D1[RTMP A]
  A --> MX2[Destination B mix] --> D2[RTMP B]
  A --> MX3[16ch / PIDs] --> D3[SRT]
  TEE --> D1 & D2 & D3
```

## Next steps

**Phase 1 (current scope):** stereo with a single common mix shared across all destinations and input keep-alive, without the "Be Right Back" slate. See [docs/plan.md](docs/plan.md).

1. Input keep-alive: output stays alive when the input drops.
2. Two programs in containers; control service, API (Companion), and UI.
3. NVENC, benchmarks, and 24-hour soak test (requires a GPU host).

**Phase 2 (targets):** 16 discrete channels with per-destination mixing, "Be Right Back" slate, SDI/NDI/OMT inputs, and panel preview.

### Pending decisions (project owner)

| Decision | Blocks |
|---|---|
| Linux host with NVIDIA GPU (GeForce: 8-session NVENC limit per system; workstation/datacenter GPUs: no artificial cap) | NVENC and the final release |
| Real 16-channel SRT receiver | Stage 6 acceptance |
| DeckLink capture card model | SDI input |

## Documentation

- [Requirements and glossary](docs/requirements.md)
- [Development plan and acceptance criteria](docs/plan.md)
- [Architecture](docs/architecture.md) · [ADR 0001: media engine](docs/adr/0001-media-engine.md)
- Research: [libobs](docs/research/libobs.md) · [inputs](docs/research/inputs.md) · [NVENC & Docker](docs/research/nvenc-docker.md) · [licenses](docs/research/licenses.md)
- [Audio matrix](docs/audio-matrix.md) · [SRT/RTMP outputs](docs/outputs-srt-rtmp.md) · [Contingency](docs/contingency.md)
- [Risks and open items](docs/risks.md)

## Security

RTMP stream keys, SRT passphrases, and any `.env` files are **never** committed to version control. Use [`.env.example`](.env.example) as a template (placeholder values only).

## Versioning

SemVer. The first pre-release (`v0.1.0`) is tagged only after the initial functional proofs pass validation. See the [CHANGELOG](CHANGELOG.md).
