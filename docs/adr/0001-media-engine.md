# ADR 0001: Media engine

- **Status:** accepted (2026-12-22). [ADR 0002](0002-live-engine-architecture.md) replaces its pipeline layout.

## Context

A program needs at least 16 **discrete** audio channels, a different mix for each destination with gains that change on air, a slate when the input fails, and destinations that cannot disturb each other. It must run for days without a screen, one container per program, sharing one GPU.

## Options

| | libobs | FFmpeg | **GStreamer** |
|---|---|---|---|
| Discrete channels | At most 8, with surround meaning (`MAX_AUDIO_CHANNELS`) | Yes | **Yes** (`channel-mask=0`) |
| Mix per destination, changed on air | 6 mixes, no channel matrix | Fixed when the process starts | **`audiomixmatrix`** |
| One encode, many destinations | Yes | Yes, but one failing output disturbs the process | **Yes, one pipeline each** |
| Runs without a screen | Needs X11 or Wayland with EGL | Yes | **Yes** |
| License | GPL | LGPL or GPL | **LGPL** |

Checked in the source of OBS Studio 33.0.1. Making libobs carry 16 discrete channels would mean a fork of its audio core, rebased on every release.

## Decision

- **GStreamer** (1.28 or later) for media.
- **Rust** with the official bindings for the engine and the control service: one language, shared types, no garbage collector in a process that runs for days.
- **Python** for the test tools.
- Production images carry no GPL codec library and no proprietary SDK. Drivers come from the host.

## Consequences

- (+) The audio requirement is met without a fork.
- (−) There are no scenes or overlays, and none are planned.
- (−) Contributors need to know GStreamer.
- OBS stays the reference for picture quality ([measurements](../measurements.md#picture-quality)).
