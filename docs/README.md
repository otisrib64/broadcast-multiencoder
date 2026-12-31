# Documentation

New to broadcasting? Start with the [glossary](glossary.md) and [How it works](../README.md#how-it-works).

## Operators

| I want to | Read |
|---|---|
| Try the demo without a GPU | [Quick start](../README.md#quick-start) |
| Choose and prepare a server | [Hardware](hardware.md) |
| Write a program file | [Configuration](configuration.md) |
| Connect OBS, vMix, YouTube, or a receiver | [Connecting your equipment](connecting.md) |
| Mix audio channels per destination | [Audio matrix](audio-matrix.md) |
| Know what viewers see when the input fails | [Contingency](contingency.md) |
| Tune SRT and RTMP outputs | [Outputs](outputs-srt-rtmp.md) |
| Diagnose failures and alarms | [Troubleshooting](troubleshooting.md) |
| Look up broadcast and project terms | [Glossary](glossary.md) |
| Check what to expect on air | [Known limitations](roadmap.md#known-limitations) |

## Integrators

| I want to | Read |
|---|---|
| Build a dashboard | [Dashboard guide](dashboard.md) and [working examples](../examples/api/README.md) |
| Control a program from Companion or a script | [API](api.md) and [OpenAPI schema](../crates/control/openapi.yaml) |
| Follow live state or replay past events | [WebSocket snapshots](api.md#live-state) and [event history and streaming](api.md#events) |
| Monitor the encoder | [Alarms](api.md#alarms) and [Prometheus metrics](api.md#prometheus) |

## Developers and reviewers

| I want to | Read |
|---|---|
| Find the code for a pipeline stage | [Architecture](architecture.md) and [repository map](../CONTRIBUTING.md#map-of-the-repository) |
| Set up, build, test, and extend the repo | [Development](development.md) |
| Understand the design decisions | [ADR 0001, media engine](adr/0001-media-engine.md) and [ADR 0002, live engine](adr/0002-live-engine-architecture.md) |
| Review integration findings and release blockers | [Integration audit](integration-audit.md) |

## Qualification and planning

| I want to | Read |
|---|---|
| See the numbers behind the claims | [Measurements](measurements.md) |
| Compare the compression by eye | [Picture comparison](picture-comparison.md) |
| Estimate encoder and network load | [Capacity model](architecture.md#capacity-model) |
| Plan four or eight SDI programs | [DeckLink qualification](hardware.md#decklink-qualification) |
| Qualify video formats and codecs | [Video plan](video-roadmap.md) |
| Understand priorities | [Roadmap and limitations](roadmap.md) |
