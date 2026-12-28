# Roadmap and limitations

## Status

**Pre-release.** Four SRT programs with eight audio channels ran for 27 hours on one GPU and recovered from 162 injected failures. Eight programs ran in a separate density test. The [16-channel CPU pilot](measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) failed all three content checks in 301 seconds at 1080p59.94. A short 720p replay passed. Physical SDI and the complete eight-program system await field evidence.

The production target is four or eight independent SDI programs. Each has 16 local channels and one video encode per used profile. The eight-program target distributes to 16, 24, 32 or more destinations. Include asymmetric loads such as 20 on one program and two on another. Establish configurable recommendations from measurement. [Resource model and failure boundaries](architecture.md#capacity-model)

## Engineering priorities

Priority describes operational importance. Qualification applies to a specific input, signal format, hardware, software build, receiver and duration.

| Priority | Scope | Evidence or next decision |
|---|---|---|
| P0 · fundamentals | DeckLink SDI, 1080p59.94, 1080i59.94 deinterlacing, 16 channels per input, sustained send and receive | Experimental capture. Prove one link, four on Duo 2 and eight on Quad 2. Verify video and every channel through loss and return |
| P0 · distribution | H.264, HEVC, SRT, RTMP, video reuse, multiple destinations and failure isolation | H.264 over SRT and RTMP is the reference. Qualify HEVC over SRT separately. Count encoders and check unaffected outputs under load |
| P1 · operations | Embedded mapping, individual API peaks, selectable freeze and frame-count recovery | Implemented in part. Physical channel identity, runtime freeze settings and independent pre/post mix metering remain open |
| P1 · picture and transport | Exact 1080p60, UHD, 4:2:2, native interlaced encoding, HEVC and AV1 over Enhanced RTMP, AV1 over SRT | Requires [receiver tests and hardware trials](video-roadmap.md#codec-and-receiver-matrix). AV1 over SRT is blocked in the engine |
| P2 · study | Rates, scaling, cadence, multiple profiles, HLG, PQ, SDR/HDR conversion, SD, cross-source timing, audio anomalies and triggers | Compare cost, precision and latency. Experimental corrective actions default to off. Operators control responses |
| P3 · later | Additional inputs including NDI, OMT and ST 2110, PAL/NTSC conversion, cross-program routing, 16 programs and multi-GPU placement | Preserve program isolation. Establish a measured need before expanding |
| P4 · deferred | Automatic GPU migration, global or universal audio matrix, per-destination delay, corruption detection and automatic clean-frame selection | Outside current qualification work |

**Long-term strategy — universal video conversion.** Preserve source precision and timing until incompatible output paths diverge. Use the [conversion plan](video-roadmap.md#hdr-and-universal-conversion) to review design choices now. Individual conversions require their own evidence.

## Next

| Order | Work and difficulty | Evidence required to advance |
|---|---|---|
| 1 | Baseline and instrumentation · small, software | Record active profile IDs, AAC count, per-track continuity, late blocks, queue levels and decoded output per destination. Preserve the eight-channel reference and API contracts |
| 2 | Isolate the 16-channel failure · investigation | At fixed 1080p59.94 compare eight and sixteen channels, recorded and live generation, then separate the generator and receiver. Keep codec, host, bitrate budget and fault script controlled. Locate the first divergence between source, bus and decoded receiver |
| 3 | Distribution · load test and targeted prototypes | With SRT fixtures sweep 1, 4 and 8 programs, 2–4 destinations each. Include stereo, full 16-channel and mixed loads. Run the [isolation experiments](architecture.md#where-isolation-can-break) before optimizing shared AAC or dispatch |
| 4 | Physical capture · hardware lab, can start alongside step 2 | Follow the [DeckLink plan](hardware.md#decklink-qualification). Confirm all connectors and all 16 channels on each, including cable pulls, format changes and stable device assignment |
| 5 | Endurance and off-air pilot · specialized equipment | Repeat 27 hours across TS wrap with four and then eight programs, including faults. Decode every destination, log unexpected losses, channel identity, sync and recovery. Complete several full events alongside the existing production encoder |
| 6 | P1 qualification · bounded prototypes | Verify each codec, transport and receiver, freeze controls, exact 60 fps, UHD, chroma and field handling independently. Repeat P0 regressions after each change |

The v1.0 milestone calls for an off-air pilot with eight channels. That pilot provides useful evidence for the reference configuration. Release scope for the SDI target requires a separate decision.

## Decisions before structural changes

- **Distribution.** How many outputs carry all 16 channels? Which mixes can change independently on air? This determines the AAC budget and how to share equivalent encodes by default without coupling live controls.
- **Signal policy.** Hold on unexpected DeckLink raster, scan or cadence. Report the mismatch. Verify transitions on real ports and define an explicit operator approval flow for new formats.
- **Contingency.** Count pictures accepted after deinterlacing. Verify field cadence and continuous audio during video-only loss.
- **Timing and precision.** Study optional cross-program alignment through NIC transmission. Benchmark high precision against measured latency and density before adopting it globally.
- **Control.** Preserve REST, snapshot WebSocket, Prometheus, contingency, delay, gain, mapping, buffer and destination commands. Incident history, configurable alarms, OpenAPI, preview, dashboard, dynamic profiles and destinations, transactional changes and a decoder await separate prioritization. Define persistence and rollback before enabling disruptive live changes.
- **Network.** Priority is open. Interface binding affects routing and reconnects. Separating media and management requires independent reachability tests under saturation. Redundant paths need a receiver strategy, independent failure domains, bandwidth and a latency budget.

## Current capabilities and studies

### Free audio mapping inside each program

The eight-channel test is the regression baseline for [16-channel qualification](audio-matrix.md#qualification-and-priorities). Inside its own program, every channel can go to any position, for each destination. Example: channel 8 goes to position 1.

It works on air, in one command, through the [API](api.md#audio-mapping). The API shows the mapping in use, and it comes back after a restart. The end-to-end test `audio_mapping` sends the 8 channels out of order and checks every output, before and after a restart.

### Event API study

Event triggers remain under study. Prioritize reporting and operator control. A proposed interface would report each event through the API, almost like a log, and any other system decides what to do with it: play a sound, light a lamp, send a message, or investigate later. The encoder itself does not need to sound anything.

A first sketch to discuss, on paper before any code:

| Question | Field | Example |
|---|---|---|
| What | `type` | `audio_lost`, `audio_returned`, `input_lost`, `destination_lost` |
| Where | `program`, `source`, `channels` | `pgm1`, `input`, `[5, 6]` |
| When | `at`, `duration_ms` | Date and time, and how long it lasted once it ends |
| How | `details` | The picture went on, two of eight channels stopped |
| Why | `cause` | `sender_disconnected`, `track_missing`, or `unknown` when the encoder cannot tell |

- **Live and history:** receive events as they happen, and ask for the recent ones afterwards.
- **Always reported:** every loss and every return. Whoever reads the API chooses which ones to use, so nothing is missed because of a forgotten setting.
- **Configurable:** what counts as an event. How long a failure lasts before it is reported (default 1 second), how long the signal is steady before it counts as returned (default 3 seconds), and which channels are watched for silence. Audio that **stops arriving** is a failure. Audio that **arrives silent** may be normal, so it is a different event, off until the user picks the channels.
- **Two ways to configure:** in the program file, read at startup, or by sending the setting through the API while it runs. Both have the same options, and the API shows the ones in use.

Today the API gives the current state and metrics, but no list of events, and it says nothing when the sound is lost and the picture goes on. Audio comes first, and the picture and the destinations use the same format.

### From 8 to 16 audio channels

Both four- and eight-program deployments target 16 channels per input. The engine already accepts 16 on input, and `aac-8x2` sends them over SRT as eight stereo tracks. The [CPU pilot](measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) exposed losses. Long qualification and a physical SRT receiver remain pending.

### Output codecs: H.264, H.265 and AV1

H.264 and HEVC are P0. Enhanced RTMP with HEVC and both AV1 paths are P1. Qualify each transport and receiver separately.

| Output codec | Today | Missing |
|---|---|---|
| **H.264** | Works over SRT and RTMP | Physical receiver and field pilot |
| **AV1** | Implemented on NVENC over Enhanced RTMP | A test with YouTube, a long test, and SRT once the mapping to MPEG-TS is final |
| **H.265** | Implemented on NVENC over SRT and Enhanced RTMP | A long test |

**Patents, to check with a lawyer before selling or distributing a product.** All three have patent holders or pools that claim fees, AV1 included, although its creators offer it royalty-free. The license of this project covers its code, not those patents, and neither does using an NVIDIA card. Notes from December 2026, not legal advice.

## Ideas under discussion

The following options are subject to operational review. The priority table above defines the current scope.

### Freeze on input loss

The [default freeze](contingency.md#freeze-and-recovery) holds the latest picture and resumes on the fifth accepted frame. Both values span 1–10. The API exposes the freeze flag and changes the mode. Editing these counts still requires a restart.

### Challenge: freeze on the last clean frame

Position selection is deterministic. Corruption can start before the selected picture, including upstream of compression. Identifying a clean picture and withholding every damaged frame would require separate detection, false-positive and latency studies. Both are P4.

### The API first, the dashboard as a separate program

The encoder is a base for a broadcast ecosystem. What matters is that any software can read its state and send it commands through the [API](api.md), which has to be complete, well documented, and flexible.

Everything an operator can set should be readable and controllable through the API:

| | Through the API today | Missing |
|---|---|---|
| **Input loss** | Force the slate or live, or return to automatic | Change freeze settings while running |
| **Delay** | Video and audio, on air, for the whole program | |
| **Audio mapping** | Any channel to any position of each destination, with its gain, on air | Adding or removing tracks |
| **Outputs** | Start, stop, and reconnect | Add, remove, and edit |
| **Resolution, frame rate, and bitrate** | | All: they are in the program file, read at startup |
| **Monitoring** | State, live updates, per-channel peaks and metrics | Events and picture preview |

**Each destination selects an address, a video profile and an audio mix.** Editing a shared video profile affects every destination using it. The delay belongs to the program and is the same for all of its destinations.

Changes would come in two kinds:

- **Real time:** simple and safe on air, applied at once. Examples: freeze, slate, delay, gain, mute, and starting or stopping an output.
- **Prepared, then confirmed:** complex, or able to interrupt the destinations. The user changes several things, reviews them, and applies them all together with one confirmation. Examples: resolution, frame rate, bitrate, audio tracks, and adding or editing outputs.

The audio mapping is kept after a restart. To decide later: how the other changes are saved. An OpenAPI description would help whoever builds on it.

Any dashboard would then be another program that uses this API. People can build their own, or connect the encoder to the software they already have. An **official dashboard**, also a separate program, may come in the far future.

### Local audio and future routing

Eight buses of 16 channels remain independent. Cross-program audio is P3. A global 128-source matrix is P4. Shared clocks, drift and isolation need evidence before extending the [local matrix](audio-matrix.md#what-synchronization-would-mean).

### Challenge: convert any format to any other

This is the strategic direction for video processing.

Ideally the program converts between all formats, in any direction: resolution, frame rate, interlaced or progressive, and SDR or HDR. Examples, all from a 1080i59.94 SDR input:

| Output | What it takes |
|---|---|
| 1080p59.94 SDR | Works today |
| 1080p59.94 HDR | SDR to HDR |
| 4K 59.94 HDR | Scaling and SDR to HDR |
| 4K 29.97 | Scaling and half the frames, which divides evenly |
| 4K 25 | Scaling and a rate that does not divide evenly |
| 4K 24 HDR | All of the above |

| Conversion | Today | Missing |
|---|---|---|
| **1080i to 1080p** | Works: 1080i59.94 becomes 1080p59.94 | |
| **Progressive to 1080i** | | An encoder that supports it, and correct fields |
| **Resolution** | Simple scaling, for each video profile | High-quality scaling to 4K |
| **Frame rate** | Simple: frames are repeated or dropped | Smooth conversion between unrelated rates |
| **SDR and HDR** | SDR only | HLG first, then PQ, then converting between HDR and SDR both ways |

Every broadcast rate and standard should be accepted on both sides:

| Family | Formats |
|---|---|
| **NTSC countries, such as Brazil and the United States** | 59.94, 29.97, and 23.976 fps; 1080i59.94 |
| **PAL countries, such as most of Europe** | 50 and 25 fps; 1080i50 |
| **Whole numbers** | 60, 30, and 24 fps |
| **Standard definition** | NTSC 480i59.94 and PAL 576i50, with their own color (BT.601) and picture shape (4:3 or 16:9) |

Today the program file already accepts all these rates in 720p, 1080, and 2160p, but only 59.94 is tested from end to end. Standard definition is refused.

Inside the NTSC or the PAL family the rates divide evenly, except 23.976. Between families, such as 59.94 to 50, they do not: that is the hard conversion.

Some limits belong to the picture, not to the program:

- 59.94 to 25 or 24 fps does not divide evenly. Dropping frames makes motion uneven, and creating new ones can leave artifacts.
- 1080 to 4K and SDR to HDR do not create detail that was never captured.
- HDR for television is progressive only (BT.2100), so 1080i HDR is not a target.

### Far future: a delay for each destination

Each SRT or RTMP destination of a program could have its own delay. Interesting, but as distant as the full audio matrix above. One delay for the whole program is enough for now.

### Perhaps a decoder, as a parallel project

The current scope covers encoding and distribution. One day a separate project may receive the SRT outputs and decode them, with all their audio channels. This encoder does not depend on it: its outputs stay in open, standard formats, for any receiver.

## Known limitations

- SRT is the qualified input path in the lab. Experimental DeckLink capture requires hardware qualification.
- The reference NVENC path converts 1080i59.94 to 1080p59.94 ([why](hardware.md#1080i)).
- An RTMP destination carries one stereo mix. Use SRT for more channels.
- There is no pass-through: the input is always decoded and encoded again.
- A destination that reconnects starts with up to 0.4 s without audio.
- If a sender adds an audio track with a *lower* PID in the middle of a session, the other tracks are renumbered on air. Announce all tracks from the start.
- If a sender sends wrong timestamps for a moment while its clock stays right, sound can be missing for about 6 s. It recovers by itself.
- **After the sender hangs for 1 to 2 s, the sound can stay late for a while.** In 47 hangs of 1.5 s, 11 left it more than 40 ms behind the picture: 77 ms at worst, and up to 49 s until it was right again. `input_sync` reports it. While it catches up, the sound plays up to 0.25% faster.
- The 1080p to 720p conversion is softer than the one in OBS, by about 3 VMAF points. At 1080p the two are level.
- `rate_control: vbr` has no ceiling yet and can spend more than `bitrate_kbps`: 7.6 Mbps for 6 in one test. Use `cbr` on air.
- OpenH264 comes from Ubuntu, so Cisco's patent license does not cover it. Check the H.264 patent terms before you distribute an image.

## Not planned

Scenes, browser sources, text overlays, transitions, screen capture, and recording. OBS and vMix do that well. This project sits after them.

## Qualification sequence for the multichannel encoder

1. **Fast regression on every change.** Run workspace tests and real SRT/RTMP with source loss, track changes and a stalled peer. Verify the clock, every channel, status transitions and restart. Keep the default transport variable-rate. Review [integration risks](integration-audit.md) before any release.
2. **Operational trials.** Repeat 30-minute steps after warm-up to expose queue saturation and compare thermal trends. Start with one SDI input and 16 discrete channels. Scale to 2, 4 and 8 programs. Sweep 8, 16, 24, 32 and higher destination counts, including 20+2. Alternate one shared recipe and incompatible profiles. Exercise slow, failed and restarted peers and one service restart. Compare H.264 and HEVC first. Qualify AV1 separately with each receiver. Treat the sweep as a proposed method. Recommend configurable operating limits only after repeatable results.
3. **Endurance.** Run 27 hours to cross the 33-bit MPEG wrap, then 72 hours for multiple cycles and memory trends. Separate the source generator and receiver. Preserve raw captures around every fault. Repeat on new driver, firmware, codec and host combinations. Fail qualification on any unexplained missing or duplicated picture, channel swap, outage or unreported transition. Record expected test disturbances separately.
4. **Reduce duplication.** Count actual encoder instances. Share compatible video and AAC by default once live gain and route changes can safely split a shared track. Benchmark before and after. Isolate failures per profile before increasing density. A shared source, fleet controller, universal converter and multi-GPU migration are separate projects.

At every step correlate input frame IDs, audio continuity and tones, A/V offset, accumulated drift, egress latency, jitter, CPU, RAM and VRAM slopes, NVENC use, queue drops, reconnect attempts, recovery duration and observable API transitions. Retain software versions and configurations. Determine tolerances from repeatable trials. Follow the [physical measurement boundary](architecture.md#qualification-boundary-and-optional-synchronization).
