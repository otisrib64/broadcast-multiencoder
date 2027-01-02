# Changelog

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows [SemVer](https://semver.org/).

## [Unreleased]

### Changed
- **Destinations with the same mix share one AAC encode, and the engine writes the SRT transport stream itself.** Together with the two changes below, one program with 32 SRT destinations that carry the same eight stereo tracks goes from 11.1 to 1.3 CPU cores on a Ryzen 7 2700X ([measurements](docs/measurements.md#less-cpu-in-the-next-version)).
- **With an SRT input and NVENC, pictures stay on the graphics card** from the decoder to the encoder, also when they are deinterlaced or scaled down. The pictures are the same, byte for byte. Cards that do not run the programs in `kernels.ptx` keep deinterlacing and scaling on the processor.
- **Faster AAC encoding, with the same output to the last bit for sound up to 0 dB.** Together with the two changes above, one program with 32 destinations and a different mix for each goes from 10.8 to 6.2 CPU cores on a Ryzen 7 2700X. The production image patches the AAC encoder of FFmpeg for processors with AVX2 and FMA; others run the original code ([proof](bench/aac_identical.sh)).

## [0.3.1] - 2026-12-31 (pre-release)

A sharper picture at 720p, an API ready for a dashboard, four fixes, and the code and the documents reorganized.

**Upgrade `bme-control` first, then the engines.** An older `bme-control` does not know the alarm `stops_not_saved`, and can show a healthy engine as unreachable while that alarm is on. An older engine refuses `if_revision`, so send it only after the engines are upgraded. Program files and commands stay the same.

### Added
- **Two people can edit the sound without erasing each other's work.** The audio mapping has a `revision`; send it back as `if_revision` and an edit based on an old copy is refused with `409`.
- `channels` in the state of each program: the names of the sound channels, also while the engine is away.
- `code` in every error of the API, which never changes, next to the text for people.
- The header `X-BME-Operator` records in the events who sent a command.
- A [guide to build a dashboard](docs/dashboard.md), with [examples](examples/api/README.md) and a description of every field.

### Changed
- The code is organized by stage of the signal (`input`, `program`, `output`, `state`), and the documents by reader: operators, integrators, and developers. Nothing changes in what the program does.
- **A profile smaller than the input keeps more detail.** The picture is scaled with Catmull-Rom instead of bilinear: 1.9 to 2.5 VMAF points more at 720p, for about 0.05 CPU core per 720p encode ([measurements](docs/measurements.md#a-sharper-720p-in-031)).

### Fixed
- **A block of sound dated more than 3 s ahead could open a gap in the sound.** It was refused, but still counted as a sign that its track was present.
- **A saved audio mapping that could not be read was lost at the next edit.** The engine now keeps one copy, `<id>.audio-mapping.json.rejected`.
- The warning about an interlaced or progressive input stayed on after the input was right again.
- Two failed saves showed one alarm. Stopped destinations now have their own, `stops_not_saved`, next to `state_not_saved` for the audio mapping.

## [0.3.0] - 2026-12-30 (pre-release)

What the operator stopped stays off air, alarms and events in the API, 16 channels with free mapping, H.265 and AV1 over Enhanced RTMP, and sound that stays with the picture when a sender hangs.

**Not proven yet:** the long battery on the graphics card ran on a revision about 14 fixes older than this one. The release itself passed the unit tests and the end-to-end tests without a card. [What was tested, and what is still missing](docs/measurements.md#before-030)

### Migration and reliability
- **The default SRT window is now 300 ms**, on the input (was 200) and on destinations whose address has no `latency` (was 125). It survives a worse network and adds the difference to the total latency. Write your own value to keep the old one.
- Confirmed video loss now freezes the latest picture. Set freeze to null and audio to silence to retain the old slate policy. [Migration](docs/configuration.md)
- The four-program example requires input passphrases. Program and destination IDs must be path-safe. Validation rejects ambiguous mixes and unsupported encoder settings.
- Expose freeze, per-channel bus peaks and pre-AAC drops. Supervise every encoded stream and retire old demux branches asynchronously.
- **A sound delay more than 2 s above the picture stopped every destination.** Now the picture goes on, over silence, until the delayed sound arrives.
- **One picture dated far into the future could end the program.** Its time is now ignored and the picture stays on air (`stray_timestamp` in the log).
- **An encoder stuck for good kept the engine from ending, so nothing restarted it.** The process now ends about 7 s after the encoder stops (`release_stuck` in the log).
- **After a sender hung or its delay changed, the sound could stay up to 100 ms away from the picture for tens of seconds, and a lasting delay of 0.6 s could silence it for 8 s.** The arrival of the input was smoothed twice, here and in the demuxer. A clock that stepped back by less than 1 s had the same effect. Now sound and picture stay within 10 ms of each other in the same tests ([measurements](docs/measurements.md#late-sender)).
- A destination that waits for a long picture delay is no longer reconnected.
- **A destination that kept reconnecting cost the others picture quality.** Every attempt asked all encoders for an extra keyframe. Now it asks only its own.
- A picture that Enhanced RTMP cannot carry is logged once, not once per frame, and the destination waits for the next keyframe.
- When a thread does not end in time, the process leaves without running the destructors that could crash it.
- **A European AC-3 track (or E-AC-3, DTS, Opus, SMPTE 302M) put the next languages in the wrong channels.** DVB announces these as private data, so the track was not counted, and every later one moved up one place. Now it takes its number and stays silent, because the engine does not decode it. **If your `audio_map` was written around this, count those tracks too.**
- **Sound that stops under a live picture now raises an alarm.** The input becomes `degraded`, naming the tracks, and the log has `input_sound` (before, everything stayed green). Coded silence is not a loss.
- **What the operator stopped never comes back by itself**, the whole program or one destination, until the next `start`. Before, a restart put everything back on air. The stop is on disk before the command is answered, the image remembers it without any setting, and a damaged file holds everything off air instead of putting everything on ([details](docs/api.md#after-a-restart)).
- A lost audio track that still sends a block now and then no longer makes the program wait for each one (285 to 300 ms uneven before, 43 to 55 ms now).
- The same now goes for a live track that thins out, two to three seconds after it does.
- **A track in LATM, the AAC form of ISDB-T and DVB-T2, ended the whole input over and over, picture included.** Now it is decoded.
- **A track that the audio map leaves out no longer touches the program.** When it hung, the picture became up to 263 ms uneven.
- **`reconnect` no longer puts a stopped destination on air.** Use `start`.
- A listener whose port is taken no longer asks for extra keyframes, which cost picture quality to the destinations with the same profile.
- A new audio mapping for one destination no longer cuts short a fade of another.
- **`bframes` or `lookahead` beyond what the encoder takes ended the engine without a message.** `validate` now refuses those, unknown `preset` and `tune` values, and `cqp`, which ignored `bitrate_kbps`.
- `clock_jumps_total` now also counts a clock of the sender that moved by more than 1 s.
- Packets marked as damaged, and impossible clock values, are ignored when reading the input. A few late packets of a lost audio track no longer count as its return.
- A program file that names a channel twice is refused when the two gains add up to more than +24 dB, as the API already did.
- **A stream key with a query (`key?ds=1`) could appear in the state and the log** when the server quoted it without the query. It is now hidden, like tokens in the address.
- An edited program file no longer makes the storage of the audio mapping report `failed`.
- **A destination that connected right after another could stay dark until the next keyframe, up to 20 s.** Its request was dropped; now it is answered half a second later.
- **A sample of infinite value in the input made `bme-control` report a healthy engine as unreachable.**
- A stop that cannot be saved is now a `critical` alarm, and a disk that takes more than 1 s to save is a `warning`. Only stops and starts wait for the disk: the slate and a mute no longer do.
- Setting the clock of the machine no longer raises or ends alarms.
- With a full disk, a crash is no longer reported as a clean end of the previous run.
- An audio command that arrives while the engine ends is refused before it changes anything.
- The engine ends within the 10 s that container runtimes allow, also with a slow disk.
- Quoted SRT secrets, and passwords with an `@`, are now hidden in messages too.
- Leave fixed MPEG-TS muxrate disabled. See [integration evidence](docs/integration-audit.md) before deployment.

### Added
- **Alarms** (`GET /alarms`): what is wrong now in every program, since when, and why. Also in the state and in Prometheus ([list](docs/api.md#alarms)).
- **Events** (`GET /events/history` and `/events/stream`): everything that happened, with a reader able to continue where it stopped. The control service keeps the history when an engine crashes ([details](docs/api.md#events)).
- `on_restart` in the program file: come back by itself after a failure (default) or wait for the operator. The state also says how the previous run ended.
- Health of each SRT connection, in and out: round trip time and packets lost, retransmitted, and given up.
- `GET /programs/{id}/config` and `/info`: the configuration in use, without secrets, the version, and the encoders of the machine.
- OpenAPI description of the whole API, at `GET /api/v1/openapi.yaml`.
- **Free audio mapping on air.** One command sends any channel to any position of any destination, all in the same instant, and the API shows the mapping in use (`GET`, `PUT`, and `DELETE …/audio/mapping`).
- Audio changes made through the API come back after a restart, with `BME_STATE_DIR`. An edited program file wins over them.
- **A missing audio track no longer delays the program.** A track that was configured but never arrived added about 200 ms to everything. Now it is silent after one second, and comes back 0.2 s after it returns.
- **One clock for sound and picture.** An uneven sender used to pull them apart by up to 93 ms; now they move together, at most 10 ms apart with the same signal.
- `input_sync` in the state, the log, and Prometheus: distance between sound and picture, unevenness of the input, and frames skipped or repeated, with `attention` and `alert` levels ([meaning](docs/api.md#sound-and-picture)).
- **Output buffer**, off by default: every frame leaves at a fixed time, so a late input or a slow encoder no longer shows as a peak of latency. It can change on air, and the state shows how much of it is in use ([details](docs/configuration.md#output_buffer)).
- `input.reserve_ms`: how late a frame may arrive.
- **H.265 over Enhanced RTMP**: `codec: h265` with `protocol: ertmp`, B-frames included. Before, H.265 went out over SRT only.
- **AV1 output** on NVENC over Enhanced RTMP: `codec: av1` with `protocol: ertmp`. Destinations of one program may mix H.264, H.265, and AV1. Tested with MediaMTX, not with a platform yet ([which codec goes where](docs/outputs-srt-rtmp.md#which-codec-goes-where)).

## [0.2.0] - 2026-12-25 (pre-release)

The live engine: SRT in, one encode, SRT and RTMP out, each destination with its own audio mix.

### Security
- **The production image contained GPL code.** Ubuntu's `libavcodec` is built with `--enable-gpl` and loaded x264, x265, and xvid into the engine process; the old gate checked only plugin and package names. The image is now built from an allowlist with an LGPL FFmpeg. **The published `v0.1.0` image has the same problem and must not be redistributed.**
- Engine and control APIs require `BME_API_TOKEN` beyond loopback. Each container receives only its own program's secrets.
- Without a token, the APIs now refuse web pages. Any site open in a browser on the same machine could send `stop` to a program.
- Keys written inside the URL, instead of in `key_env`, are also removed from errors that quote them alone.

### Added
- `bme-engine run`: live SRT ingest, slate, 8–64 channel matrix, A/V delay, and isolated SRT/RTMP destinations ([ADR 0002](docs/adr/0002-live-engine-architecture.md)).
- `tests/e2e`: acceptance suite with real SRT/RTMP peers and injected failures, plus a latency and load benchmark. CI runs it against the production image.
- OpenH264 as CPU encoder in the production image.
- A demo without a GPU (`docker/compose.demo.yml`), a guide for each subject in `docs/`, including [how to connect OBS, vMix, and platforms](docs/connecting.md), and a README in Portuguese.
- End-to-end tests on NVENC, over a bad network, and across the 26.5 h clock wrap; `tests/e2e/soak.py` for endurance.

### Fixed
- **1080i output on NVENC was silently wrong**: RTX 40 cards and earlier cannot encode fields, and the driver wove both into progressive frames without an error. `interlaced: preserve` is now refused with 1080i input on every encoder but x264; use `deinterlace`, as the example does.
- NVENC H.264 is always High profile; left alone it chose Constrained Baseline.
- `measure_sync.py` decoded audio and video on different time origins; A/V sync results from before this fix are not reliable.
- Memory no longer grows with each input reconnection (it was 120 MB after 24 of them).
- A sender that announces its audio tracks gradually no longer loses the connection, nor waits 8 s to reconnect.
- A delay above 5 s no longer takes every destination off the air while it fills up.
- An SRT client that connects and sends nothing no longer keeps the real sender out: it is dropped after 5 s.
- An SRT destination in `listener` mode delivers the present to its receiver. It used to start with 2 s of old video, then a gap as long as the wait. It also reopens at once when the receiver leaves.
- An input in `caller` mode calls again within 2 s, instead of up to 30 s, and no longer delays the shutdown.
- **4:2:2 and 10-bit H.264 input never went on air on a GPU server**: the GPU does not decode it, and the engine reconnected forever. Such input is now decoded on the CPU.
- Full-range input leaves as limited range. It used to be relabeled only, with wrong contrast.
- A stuck log reader no longer freezes the engine: lines are dropped and counted.
- Gain changes too small for their ramp now reach their target, and a gain on a channel the program does not have is refused.
- Configuration limits for `latency_ms`, `audio_map`, and `bitrate_kbps`; larger values used to overflow.

### Changed
- **License: `GPL-2.0-or-later`**, replacing `Apache-2.0 OR MIT`. The production image still carries no GPL codec. See `CONTRIBUTING.md` to take part.
- `bme-control` mirrors the real engines instead of simulating them. The telemetry ingest endpoint and the `Simulated` mode are gone; WebSocket sends full snapshots.
- Configuration is strict: unknown fields and invalid names are errors. `fps` is in frames, so 1080i59.94 is `30000/1001`.
- `bench/e1`, `e3`, and the old `e4` are gone: the end-to-end tools do the same with the real engine.
- The prototypes in `poc/` are gone; the media analyzers live in `tests/media`.
- Releases publish the exact image that passed CI, and no longer run without CI.

### Known limitations
See [Roadmap and limitations](docs/roadmap.md).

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
