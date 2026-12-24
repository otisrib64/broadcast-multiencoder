# Development Plan

Current licensing: [GPL-2.0-or-later (ADR 0003)](adr/0003-project-licensing.md). The original licensing recorded in the completed stages is historical.

Status legend: ⬜ not started · 🟨 in progress · ✅ proven (with evidence) · ⏸ blocked on hardware

### Operational Milestone (updated 2026-12-23)

Target baseline: **4 simultaneous independent encoders** (1 container/program), **8 discrete audio channels/program** (expandable to 16–64), **1080i and 1080p** without mandatory conversions, **independent configurable A/V delays**, **CBR** distinguishing video vs. transport bitrate, **OBS quality parity**, **SRT + RTMP** with auto-reconnect and isolation. Reference hardware: **Ubuntu Server 26.04 LTS** on a **Proxmox VM** with **RTX 4070 Ti 12 GB (Ada Lovelace)** GPU passthrough and **Blackmagic DeckLink Duo 2** (future expansion: **Blackwell** + **DeckLink Quad 2**). HDR, 4K, and ST 2110 are preserved architecturally but deprioritized.

| # | Stage | Where | Status | Acceptance criteria |
|---|---|---|---|---|
| 1 | Environment inspection, repo setup, documentation skeleton | Mac | ✅ | Repo created; no secrets; dual-licensed `Apache-2.0 OR MIT`; Zero-GPL gates active |
| 2 | Research + ADR 0001 (+ Ada vs. Blackwell & DeckLink analysis) | Mac | ✅ (GStreamer + Rust accepted; hardware gates open) | ADR backed by evidence; every claim tagged `[P]`/`[E]`/`[O]` |
| 3 | Synthetic 1080p/1080i59.94 source + 16 identifiable tones → file | CI / Mac | ✅ CPU | `ffprobe` confirms cadence, `field_order`, color; 16ch FFT analyzer passes |
| 4 | SRT input → output, with A/V sync | Mac | ✅ CPU (1080p 3/3, 1080i 2/2) | Sync < 1 frame; nominal cadence accurate in both p and i |
| 5 | Single encode (video + stereo) shared across N destinations (2 RTMP + 1 SRT) | Mac | ✅ CPU (1080p 2/2, 1080i 2/2) | All 3 destinations receive 100% identical video packets; single encode |
| 6 | **Isolated destinations**: dedicated pipeline per destination + exponential-backoff reconnection | Mac | ✅ CPU (1080p 2/2, 1080i 1/1) | Dropping/throttling 1 destination causes zero drops on others; failed destination auto-recovers on next keyframe |
| 7 | **Input keep-alive**: input drops → output continues (black + silence); input returns → continuous timestamps | CI (CPU) | ✅ CPU (5 s CI + 15 s periodic) | `fallbackswitch` + `audiomixer` keeps output alive across outages; zero backward PTS jumps and exact nominal cadence on video and audio |
| 8 | **Live Rust engine + 4 concurrent engines** (delays, 8ch audio, CBR video/transport split) | CI / Linux | ✅ CPU | `tests/e2e/run.py` and `bench.py --engines 4`: no dropped frame, no lost unit across input loss |
| 9 | Control service (`bme-control`), Companion API, Prometheus, minimal Web UI | CI / Mac | 🟨 (REST/WS/Prometheus on real engines ✅; Web UI pending) | Multiple clients stay in sync; stream keys are never returned by the API |
| 10 | **Hardware qualification (Proxmox VM + RTX 4070 Ti + DeckLink Duo 2)**: E1 (4×/8× NVENC + interlace probe), E2 (CUDA/VUI), E3 (DeckLink + 27 h soak), E4 (CBR VMAF/PSNR vs. OBS); `v1.0.0` | GPU Host | ⏸ blocked on hardware | Measured numbers; 24–27 h with zero drops/leaks; empirical Ada 1080i decision + OBS quality parity |

### Preserved Expansion Targets (Architecture Ready, Deprioritized for Initial Milestone)

| Target | Existing foundation |
|---|---|
| 16–64 discrete channels per program | `AudioBusSpec` (up to 64ch), `poc/tools/analyze_channels.py`, `audiomixmatrix` proven in Stages 3–4 |
| 8+ simultaneous programs (DeckLink Quad 2 / multi-GPU) | 1-container-per-program Compose template + central `bme-control` |
| Blackwell native 4:2:2 + H.264 interlaced NVENC | `VideoProfile.chroma` (`yuv422`) + `VideoProfile.interlaced` (`preserve`) in `bme-core`; `docs/research/ada-vs-blackwell-decklink.md` |
| HDR (`BT.2100 HLG/PQ`), 4K, eRTMP, ST 2110, NDI, OMT | `ColorSpace`, `DestinationProtocol::Ertmp`, `InputType::St2110`/`Ndi` already modeled in `bme-core`; `bench/e2_hdr_color_vui.sh` |
| Panel preview | An extra low-resolution encoder branch in the program pipeline |

## Roadmap

In order. Each step has a condition to move on.

| # | Step | Needs | Done when |
|---|---|---|---|
| 1 | **NVENC on the lab GPU**: one engine, then four | Access to the Proxmox GPU | E2E passes with `encoder: nvenc`; sessions, VRAM, and latency recorded (`bench/e1`) |
| 2 | **1080i decision on Ada**: deinterlace, or change GPU | Step 1 | `--probe-interlaced` result recorded and an ADR written |
| 3 | **Clock drift with a real sender** (the servo is proven in unit tests) | A sender on another machine | One hour with a sender about 100 ppm off: no click, sync unchanged |
| 4 | **24–27 h soak** with input and destination failures | Steps 1 and 3 | No growth in RSS or descriptors, no unexplained drop (`bench/e3`) |
| 5 | **Impaired network**: loss, jitter, and reordering on SRT | Linux `netem` | Limits documented per latency window |
| 6 | **Picture quality vs. OBS** | Step 1 | VMAF/PSNR recorded (`bench/e4`) |
| 7 | **Off-air pilot** in parallel with the current encoder | Steps 1–5 | Several full events without intervention |
| 8 | **DeckLink SDI input** | DeckLink Duo 2 | Same E2E criteria with an SDI source |
| 9 | Web UI and Companion module | — | Operators can run a program without the API |

`v0.2.0` can be tagged after step 1, `v1.0.0` after step 7.

## Test signals

- **Channel identity:** channel *n* = a sine tone at a unique prime frequency (211…1709 Hz, −20 dBFS). No frequency is a harmonic of another, so summing, swapping, and crosstalk show up immediately in the FFT of each output. Single source of truth: `poc/01-synthetic/channels.py`.
- **Gain:** the measured level of each tone in the output is compared against the expected matrix cell gain.
- **A/V sync** (from Stage 4 onward): white flash + 40 ms beep once per second; offset between the flash frame and the beep onset is measured on the output (target: < 1 frame).

## Versioning policy

- `v0.1.0` (pre-release) once Stages 3–5 are ✅ on CPU, with NVENC explicitly marked as pending.
- Every release includes a Git tag, a GitHub Release (changes, limitations, completed validations), a container image with the `org.opencontainers.image.revision` label, and an immutable tag (`0.1.0`, `sha-<short>`); `latest` is never the sole tag.
- Configuration files include `config_version`; any breaking schema change increments it and documents the migration.

## CI

| Check | CI (GitHub Actions) | Periodic (daily 06:00 UTC) | Requires hardware |
|---|---|---|---|
| Rust workspace (`fmt`, `clippy -D warnings`, `cargo test`, `cargo-deny` Zero-GPL + RustSec) | ✅ | ✅ | — |
| Python unit tests (`pytest`: analyzer, destination safety, PTS continuity) | ✅ | ✅ | — |
| Zero-GPL production image (`Dockerfile.engine`: Rust binaries + Ubuntu 26.04 + `fallbackswitch`) | ✅ | ✅ (`--no-cache`) | — |
| Full Stage 3 proof on CPU (1080p/1080i 16ch FFT) | ✅ (amd64) | ✅ | — |
| Stage 7 Input Keep-Alive (`fallbackswitch` failover + recovery + PTS continuity) | ✅ (5 s outage) | ✅ (15 s outage) | — |
| NVENC, session count, VMAF | — | — | NVIDIA GPU |
| SDI input | — | — | DeckLink |
| 24-hour soak / load test | — | — | Dedicated host |

## Evidence

### Stage 3 on CPU (2026-10-29, Mac arm64, OrbStack, GStreamer 1.26.2 / Debian trixie)

| Check | 1080p59.94 | 1080i59.94 |
|---|---|---|
| `ffprobe` video | h264 1920×1080, `60000/1001`, `progressive` | h264 1920×1080, `30000/1001`, `field_order=tt` |
| Color | bt709 / bt709 / bt709, `tv` range | same |
| Reference MKV (1× 16-channel S24 PCM track) | 16/16 OK at −20.0 dBFS | 16/16 OK |
| TS with 8 stereo 48 kHz AAC PIDs | 16/16 OK, every pair on the expected PID | 16/16 OK |
| Negative test (channels 5↔6 swapped + channel 1 summed into 2) | analyzer flagged channel swap and unexpected sum, exit 1 | — |

Notes:
- `matroskamux` accepts 16-channel PCM with `channel-mask=0` (proven).
- Under `gst-launch`, `audiomixmatrix` does not accept the `matrix` property (the parser cannot convert nested arrays into `GValueArray`). Pair selection used explicit `audioconvert mix-matrix`. The programmatic engine must use the direct API (confirmed in Stage 4).
- Pending from this stage: NVENC (3N) and the A/V sync marker (added in Stage 4).

### Stage 4 on CPU (2026-10-29): SRT sender → `poc/02-srt/engine_poc.py` → TS (x264 + 8×AAC)

| Check | Result |
|---|---|
| Identity of all 16 channels after SRT + decode + `audiomixmatrix` + re-encode | ✅ 16/16 in 3 of 3 runs |
| Explicit PID-to-channel map (independent of pad/PMT order) | ✅ sender PMT lists `0x106` before `0x105`; engine maps both correctly |
| PMT version change (`tsdemux` recreates program pads) | ✅ PID is relinked to the same branch (`pid_relinked`) without crashing the engine |
| `audiomixmatrix.matrix` via PyGObject (`Gst.ValueArray`, requires `python3-gst-1.0`) | ✅ proven; branch is assembled programmatically before linking |
| A/V sync **at sender output** (1 AAC generation, raw capture) | constant +21.0 ms = AAC priming delay (1024 samples) |
| A/V sync **at engine output** | +22.9 to +25.2 ms ⇒ engine adds **+1.9 to 4.2 ms** (< 1 frame) |
| Output cadence (`r_frame_rate`) | ⚠️ `60000/1001` in 2 runs and **`60/1` in 2 runs** (average always `60000/1001`), under investigation |

Lessons recorded:
- `interleave` numbers channels by the **order pads are requested**, not by the `sink_N` pad name. Under `parse_launch`, this order varies; pads must be requested programmatically in fixed order (fixed in the sender; the engine already did this). PoC 01 (`gst-launch`) depends on pipeline description order.
- FFmpeg remuxing with `-c copy` into MPEG-TS **renumbers PIDs**. Captures for PID-level analysis must be raw (`srtsrc ! filesink`).
- In PyGObject, buffers inside pad probes are read-only. Sync markers use `GstController` (`videobalance.brightness`, `volume.volume`) keyed by timestamp.

Verification round after fixes (2026-10-29, same host):

| Configuration | Runs | Sync at engine output | `r_frame_rate` |
|---|---|---|---|
| Fixed caps + VUI, **no compensation** | 3 | stable **+22.3 ms** (spread < 0.3 ms) | ✅ `60000/1001` in 3/3 |
| Fixed caps + VUI, **with compensation** via `Pad.set_offset(+21.3 ms)` on video pre-mux | 3 | +22.0 / **+46.8** / +22.7 ms (unstable) | ❌ `60/1` in 2/3 |
| 1080i, with compensation | 2 | failed | ❌ `30/1` |

Conclusions:
- Intermittent cadence drift was fixed by placing fixed caps before `x264enc` + VUI signaling (proven without compensation).
- **Compensation via `Pad.set_offset` was rejected**: it destabilizes the muxer. It remains in code only as an experimental option defaulting to 0.
- Absolute sync remained at +22.3 ms (≈ one AAC generation of priming + 1 ms), so the < 1 frame criterion was **not** yet met.

Stage 4 sign-off (2026-10-29, same host, both sender and engine compensating 1024 samples):

| Format | Runs | 16ch identity | A/V sync (engine output) | Cadence (VUI + PTS jitter) | Color / fields |
|---|---|---|---|---|---|
| 1080p59.94 | 3/3 ✅ | ✅ | +1.7 / +2.3 / +2.7 ms (≈ 0.1–0.17 frame) | ✅ VUI `60000/1001`; max deviation 11.5–17.5 ticks | ✅ BT.709 limited, progressive |
| 1080i59.94 | 2/2 ✅ | ✅ | −15.4 / +6.4 ms (≈ −0.46 / +0.19 frame) | ✅ VUI `30000/1001`; max deviation 53–65 ticks | ✅ BT.709 limited, `tt` |

How it was solved:
- **AAC priming:** an `identity` element after each `avenc_aac` advances PTS/DTS by 1024 samples (21.333 ms) inside the `handoff` callback, while a read-only probe upstream drops packets containing only priming samples. In `gst-python` 1.26, `buffer.pts` is immutable in pad probes (`NotWritableMiniObject`), but writable inside `handoff`.
- **Cadence:** `ffprobe`'s `r_frame_rate` is a heuristic that flips to `60/1` on a 1-tick jitter. Acceptance moved to `poc/tools/verify_cadence.py`: VUI timing check + max PTS deviation ≤ 1 ms.

Observations (non-blocking):
- At the start of a live SRT stream, a few frames emerge ~0.3 ms (1080p) / ~0.7 ms (1080i) shorter. Hypothesis: `tsdemux` clock-skew correction. **Production engine:** re-time output to exact nominal cadence while preserving A/V alignment.
- In 1080i, offset varies by roughly one field across runs. Hypothesis: alignment of the 59.94p marker with the interlaced field pair depends on which frame the live source starts on. Stays within half a frame.

### Stage 5 on CPU (2026-10-30): single encode → 2 RTMP + 1 SRT (local MediaMTX recording received streams)

| Check | 1080p59.94 (2 runs) | 1080i59.94 (2 runs) |
|---|---|---|
| Common stereo (channels 1–2) accurate across all 3 destinations | ✅ | ✅ |
| A/V sync per destination | +1.0 to +2.0 ms | within 1 frame |
| Cadence (VUI + PTS) | ✅ SRT ≤ 1 ms; RTMP ≤ 2 ms | ✅ (max 123 ticks = 1.37 ms on RTMP) |
| **Single encode**: identical video packets across destinations | ✅ **100%** (≈ 700 packets per destination) | ✅ 100% |

Findings:
- `flvmux` requires H.264 `avc` / AAC `raw`, whereas `mpegtsmux` requires `byte-stream` / ADTS. A single parser before `tee` triggers `not-negotiated`; placing one parser **per destination** solves it (repacketization only, no re-encode).
- `rtmp2sink` requires `rtmp://host/app/stream` (e.g., `live/dest_a`).
- FLV timestamps have integer-millisecond precision: at 29.97 fps, 33.367 ms alternates between 33 and 34 ms. RTMP cadence tolerance is therefore 2 ms.
- MPEG-TS PTS is 33-bit; combined with `x264enc`'s 1000-hour initial offset, PTS wraps around mid-file. `verify_cadence.py` now unwraps 33-bit PTS values.
- **Intermittent failure (1 of 5 runs):** MediaMTX closed one destination's RTMP connection near the end, and the error **tore down the entire pipeline**. This directly motivated Stage 6 (isolated destinations).

### Stage 6 on CPU (2026-10-30): isolated destinations with reconnection

**Design:** each destination runs in its **own pipeline**. The encoding pipeline hands off samples via `appsink` (no sync, drops if full), and each destination ingests them via `appsrc` (max 2 s, `leaky-type=downstream`, `handle-segment-change=true`). Rationale: with `tee → queue → sink` inside one pipeline, a failing sink returns `FLOW_ERROR` to `tee`, taking down the encoder and every other destination (the intermittent failure seen in Stage 5). On failure, only that destination's pipeline is discarded and recreated with exponential backoff (1, 2, 4… up to 30 s, ±20% jitter). On recovery, nothing is sent until the first keyframe arrives, and an immediate keyframe is requested from the encoder. The `streaming` state is only declared once the sink proves active data transfer (RTMP: `in-bytes-total > 0`; SRT: `bytes-sent-total > 0`).

**Test (30 s):** `dest_a` (RTMP) and `dest_c` (SRT) target one MediaMTX instance; `dest_b` (RTMP) targets a second instance. At `t=6 s`, `dest_b`'s server is stopped; at `t=14 s` it comes back up; from `t=20 s` to `t=24 s` it is frozen (`docker pause`).

| Check | 1080p (2 runs) | 1080i (1 run) |
|---|---|---|
| `dest_a`/`dest_c`: recorded frames (minimum = duration − 1 s) | 1790–1792 / 1777–1778 (min 1738) ✅ | 895 / 889 (min 869) ✅ |
| `dest_a`/`dest_c`: cadence with zero gaps during outage | ✅ | ✅ |
| `dest_a`/`dest_c`: sync, channel identity, bit-exact video (100%) | ✅ | ✅ |
| `dest_a`/`dest_c`: zero failures recorded | ✅ | ✅ |
| `dest_b`: reconnecting → attempts 1–3 fail while server is down → attempt 4 connects | ✅ | ✅ |
| `dest_b`: post-recovery recording starts on a keyframe with correct stereo | ✅ | ✅ |

Findings:
- `appsrc.push-sample` ignores the sample's segment by default. Without `handle-segment-change=true`, video (shifted +1000 h by `x264enc`) and audio end up hours apart at the destination muxer.
- **1080i measurement tool:** measuring the white flash per interlaced frame is ambiguous (if field/frame phase shifts, the detector skips a frame). `poc/tools/measure_sync.py` now measures **per field** (`separatefields`) on interlaced video; the acceptance threshold remains 1 frame.
- **Pending verification:** under per-field measurement, the 1080i offset jumps by **one field** (~16.7 ms) mid-way through 30 s runs, still staying within 1 frame. Hypothesis: the live test sender's `interlace` element slips field phase. Needs confirmation by measuring a raw capture directly from the sender.

### Stage 7 on CPU CI (Ubuntu 26.04, GStreamer ≥ 1.28, `fallbackswitch` + `audiomixer`)

**Design (`poc/04-keepalive/`):** independent video and audio `fallbackswitch` elements (`priority=0` live primary, `priority=1` black video / silence audio fallback) fed into `videorate` (video) and `audiomixer` (`GstAudioAggregator`, audio) before encoding (`x264enc` + `avenc_aac` → `mpegtsmux`). A timed buffer-drop probe simulates a total primary outage and `pts_continuity.py` validates 33-bit unwrapped PTS monotonicity, max inter-packet gap, total duration, and `primary -> fallback -> primary` JSONL transition logs.

| Run | Outage | Video result | Audio result | Transitions |
|---|---|---|---|---|
| CI push (`run #51396896569`) | 5 s (`t=3..8 s`, 150v / 235a dropped) | ✅ 366 pkts, 12.17 s, max gap `33.3 ms`, `0` backward jumps | ✅ 569 pkts, 12.12 s, max gap `21.3 ms`, `0` backward jumps | ✅ `primary -> fallback -> primary` (V & A) |
| Periodic suite (`run #51397723895`) | 15 s (`t=4..19 s`, 450v / 703a dropped) | ✅ 726 pkts, 24.17 s, max gap `33.3 ms`, `0` backward jumps | ✅ 1132 pkts, 24.13 s, max gap `21.3 ms`, `0` backward jumps | ✅ `primary -> fallback -> primary` (V & A) |

Findings:
- **Real audio PTS bug caught and resolved:** `fallbackswitch` emits a downstream `SEGMENT` event on every pad switch. With `audiorate` alone (even at `tolerance=0`), `avenc_aac` drained and re-initialized on each `SEGMENT`, emitting `-21.3 ms` AAC priming backward PTS jumps (`backward_jumps=2, worst=21.07 ms`). Replacing `audiorate` with `audiomixer` (`latency=40 ms`, LGPL) unifies every switch into a single running-time sample grid with one unbroken output `SEGMENT`, eliminating backward audio PTS jumps completely (`0.00 ms`).
