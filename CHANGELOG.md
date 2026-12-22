# Changelog

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-10-30 (pre-release)

First functional proof validated on CPU (Phase 1, Stages 3–6). Not a finished product: reproducible feasibility proofs for the media engine.

### Changed
- `measure_sync.py` now measures per field on interlaced video; `verify_cadence.py` handles 33-bit PTS wraparound and supports configurable tolerance.
- Scope split into two phases: Phase 1 uses stereo with a common mix and input keep-alive; 16 discrete channels with per-destination mixing and the "Be Right Back" slate become Phase 2 targets.

### Added
- Initial repository structure, consolidated requirements, staged development plan, risk register, and ADR 0001 (proposal).
- Technical research: `libobs` 33.0.1 audio limits, inputs, NVENC/Docker, and licensing.
- PoC 03 (Stage 6): each destination in its own pipeline, with exponential-backoff reconnection, keyframe-aligned recovery, and state tracking based on sink statistics; tested against server drop, recovery, and freeze.
- PoC 03 (Stage 5): single encode shared across 2 RTMP + 1 SRT destinations, with bit-exact video packet verification across outputs.
- PoC 02: SRT ingest with explicit PID-to-channel mapping, sync markers, and A/V sync measurement tool.
- PoC 01: synthetic 1080p59.94 / 1080i59.94 source with 16 identifiable tones and channel analyzer.

### Known limitations (0.1.0)
- CPU only (`x264`). NVENC, concurrent GPU sessions, and visual quality vs. OBS are **not yet validated** (no NVIDIA host available).
- No input keep-alive, no API/UI, and no simultaneous 2-program execution yet.
- Test runs up to 30 s, single host, without simulated packet loss.
- 1080i: A/V offset shifts by one field during longer runs (still within 1 frame); root cause under investigation.
