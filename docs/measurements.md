# Measurements

December 2026 and January 2027, GStreamer 1.28.2. GPU: NVIDIA RTX 4070 Ti, driver 620.70. Unless a section says otherwise, every number comes from a tool in this repository, so you can [repeat it](../bench/README.md) on your hardware.

**Not measured:** a real SRT receiver, DeckLink, and any other GPU, except for one test on an RTX 2080 Ti.

## 16-channel SRT pilot on CPU, 26 December 2026

Linux arm64 VM, x264, one program, eight stereo AAC tracks, software sender and receiver. These measurements are separate from the 4070 Ti runs.

| Check | Live generation, 1080p59.94 | Recorded source replay, 720p59.94 |
|---|---|---|
| Duration and load | 301 s, synthetic source, encoder and receiver on the same VM, other build activity | Short 22 s capture, isolated replay |
| Sender replacement to live | 4.15 s | 3.94 s |
| Audio integrity | All three sampled content checks failed, including missing tones and A/V offsets in the hundreds of ms | All 16 tones and levels passed before and after replacement |
| Timing | Five complete transport segments, 11,517 dropped input frames | All eight AAC timelines monotonic, max step 21.345 ms, zero late audio blocks, seven dropped input frames |
| First pair A/V offset | Outside the 21 ms budget | −0.11 ms before, −7.76 ms after |

The 16 API peaks were close to −20 dBFS in a live snapshot even though decoded output failed later. The two runs differ in load, source and raster. They do not isolate the cause. Repeat with a separate generator at 1080p59.94 before proceeding to the [27-hour qualification plan](audio-matrix.md#qualification-and-priorities).

## Density

Production image on a server with 12 CPU threads, 1080p59.94, 6 Mbps CBR, 8 audio channels.

| Measurement | 4 engines | 8 engines |
|---|---|---|
| Frames dropped, destination failures | 0 | 0 |
| CPU per engine | about 0.25 core | about 0.25 core |
| Memory per engine | 648 MB | 673 MB |
| GPU memory, total | 1.9 GB | 3.7 GB |
| Latency, source to decoded output (median) | 718 ms, of which 320 ms are SRT windows | same |

With four engines the encoder stays at 35–45%, the card at 51 W and 45 °C.

### How many fit on one RTX 4070 Ti

One container per engine, 14 CPU threads, 1080p59.94, `hq`, two B-frames, 60 s each. Every profile takes one NVENC session, however many destinations share it. Lower profiles are 720p and 480p.

| Programs | Profiles each | Destinations each | Codec, preset | Encoder load | Frames dropped |
|---|---|---|---|---|---|
| 4 | 1 | 2 | H.264, `p5` | 42% | 0 |
| 4 | 1 | 8 | H.264, `p5` | 42% | 0 |
| 4 | 3 | 3 | H.264, `p5` | 67% | 0 |
| 6 | 1 | 2 | H.264, `p5` | 59% | 0 |
| 7 | 1 | 2 | H.264, `p5` | 70% | 0 |
| 8 | 1 | 2 | H.264, `p5` | 76% | **7,248** |
| 8 | 1 | 2 | H.264, `p4` | 45% | 0 |
| 8 | 1 | 4 | H.264, `p4` | 48% | 0 |
| 6 | 2 | 2 | H.264, `p4` | 52% | 0 |
| 8 | 1 | 2 | H.265, `p5` | 56% | 0 |
| 8 | 1 | 2 | AV1, `p5` | 53% | 0 |

**For 8 programs in H.264 use `p4`, or change to H.265 or AV1. With `p5` plan for 7.** Runs of 200 s with 7 programs in `p5`, and with 8 in H.264 `p4` and in H.265, lost nothing either.

Eight in H.264 `p5` are at the limit, and the average load does not show it. In 15 runs of 40 s or more, 11 lost pictures, with and without the changes of 0.3.0. The loss begins after some 25 s. An earlier version of this page said that eight and even ten fit: those runs took 20 s and ended before the loss began.

Measured with `tests/e2e/capacity.py`. For AV1 it reads the counters of the engine only; the other codecs also have their output recorded and checked.

The card has two NVENC units, and the driver shares the work between them without any setting. Measured with FFmpeg at full speed and the same encoder settings: one encode reaches 379 frames per second, two reach 712 together, and three only 735. A single encode uses one unit.

## 27 hours with failures

Four engines from the production image, 27 h, live senders. One sender was exact, one 100 ppm fast, one 100 ppm slow. The fourth engine had a failure every 10 min: sender killed or frozen, RTMP server killed or frozen. The MPEG-TS clock wraps every 26.5 h, and the test crossed that point.

| | Result |
|---|---|
| Frames lost to lateness or full queues | 0 |
| Output segments checked for gaps and backward timestamps | 6472, all clean |
| Checks of sync and channel identity | 1217, all passed |
| Failures recovered | 162 of 162: new sender on air in 3.7–4.8 s, RTMP back 0.5–0.7 s after its server |
| A/V sync, exact sender | −12.7 to −11.6 ms |
| A/V sync, ±100 ppm senders | −16.3 to +8.1 ms |
| A/V sync, engine with failures | −17.3 to +8.1 ms |
| Memory, engines without failures | 542–561 → 545–564 MB |
| Memory, engine with failures | 542 → 565 MB, highest 581 MB, no steady growth |
| File descriptors | constant |
| GPU | encoder 39% (peak 51%), 48 W, at most 47 °C |

**Frames skipped on purpose are not in that zero.** The output keeps its own steady clock. One frame is 16.7 ms, so a sender that runs 100 ppm fast makes the engine skip one frame about every 167 s, and a slow one makes it repeat one. Over 27 h that is about 580 frames, calculated from the clocks and not counted by the engine.

The soak ran the engine code of 0.2.0, built before the version number changed.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/soak-sync-dark.svg">
  <img src="images/soak-sync-light.svg" alt="A/V sync of four engines over 27 hours: every measurement stays between -17.3 and +8.1 ms">
</picture>

## One hour of everything at once

RTX 4070 Ti, 26 December 2026, with the [output buffer](configuration.md#output_buffer) code. Five programs sent SRT and RTMP to a receiver in another container, two latency probes ran the whole hour, and one more slot ran tests in sequence: 8 to 12 encoder sessions, 11 most of the time.

| Total latency, 1199 marks each | Buffer off | Buffer on (50 ms) |
|---|---|---|
| Picture, median (lowest to highest) | 500 ms (441 to 525) | 764 ms (741 to 782) |
| Sound, median (lowest to highest) | 484 ms (413 to 510) | 758 ms (729 to 770) |
| Pace of the output, sender hangs for 150 ms | 165 to 181 ms uneven | 21 to 22 ms uneven |
| Pace, one audio track hangs for 250 ms | 253 to 254 ms uneven | 21 to 22 ms uneven |
| Pace, encoder thread hangs for 150 ms | 158 to 165 ms uneven | 22 ms uneven |

- No input frame dropped, no late sound, and no late unit in the five programs and the two probes. All 546 one-minute recordings passed.
- The deliberately uneven sender made the frame lock skip 35 frames and repeat 4, all in its first 4 minutes.
- Sender lost six times: back in 1.2 to 1.3 s. Receiver lost six times: the output was already back at the first check.
- 34 combinations of picture, format, channels, delays, codecs, B-frames, and buffer, twice: no failure. 17 scenarios, twice: no failure.
- Encoder use 70% (median) and 96% (highest). Memory of the programs did not grow, except about 20 MB in the one that lost its sender.
- With `transport_bitrate_kbps`, the PCR ran up to 1056 ms ahead after a cut from a still to a busy picture. Without it, never.

One hour does not show slow leaks, and the receiver was software.

## Twelve hours of everything at once

RTX 4070 Ti, night of 27 to 28 December 2026, with code from before 0.3.0. Five programs sent SRT and RTMP to a receiver in another container, one latency probe ran all the time, and one more slot ran 44 rounds of the short tests. Program 1 had a failure every 5 min; program 5 had a deliberately uneven sender.

| | Result |
|---|---|
| Programs restarted | 0 |
| One-minute recordings of the four programs without failures | 5737, all passed |
| Failures recovered | 143 of 143, 1.2 s at worst |
| Total latency, picture, buffer on | 764 ms at the start, 765 ms at the end |
| Memory, programs without failures | at most 5 MB of growth |
| Memory, program with failures | 656 MB in the first hour, then 720 to 730 MB |
| Short tests | 1254 passed, 4 failed |

**Every failed check was traced to the test itself**, and the tests were corrected:

| What failed | Why | How we know |
|---|---|---|
| Sound level of program 1, in 3 moments | The engine was catching up after a hang and played 0.25% faster. The test measured only the exact frequency | Every tone of the 6 recordings is there at the right level |
| Alignment of the audio tracks, 3 times | A recording can start and end in the middle of a group of packets. The test accepted one of the two, not both | Under load, 4 of 105 new connections started that way, with right timestamps and no gap |
| Packets lost on the bad network, once | The 120 ms SRT window was too short for that network | Plain SRT, without the engine, lost packets in 8 of 10 runs at 120 ms and in 0 of 5 at 300 ms |

The original recordings of the last two were already overwritten, so those causes were reproduced and not read from the failure itself. The night also showed a real fault: after 11 of 47 hangs of 1.5 s the sound stayed more than 40 ms late, 77 ms at worst, for up to 49 s. It is corrected in the next section.

## Late sender

28 December 2026, 720p59.94 with OpenH264 in an ARM virtual machine, not on the GPU. A flash and a beep were compared in the recorded SRT output, from 2 s after the sender had caught up. Three runs of each case per engine; the worst mark of the three is shown.

| Sender | Before | After |
|---|---|---|
| Hangs 1.5 s, catches up at 1.6 times real time | 58 ms | 9 ms |
| Hangs 1.5 s, catches up at 2 times | 101 ms | 8 ms |
| Hangs 1.5 s, catches up at 2.5 times | 89 ms | 10 ms |
| Hangs 0.9 s, catches up at 1.3 times | 97 ms | 9 ms |
| Becomes 0.6 s late for good | 96 ms | 9 ms |
| Longest silence in that last case | 8.1 s | 1.4 s |

**Cause:** the engine smooths the arrival of the sender's clock, and the demuxer smoothed the result once more, over 125 references. While that second filter followed a correction, sound and picture were timed by different clocks. The demuxer now gets the sender's own even clock, and the correction is added to each unit when it leaves the demuxer.

`slow_catch_up` and `lasting_delay` in `tests/e2e/run.py` repeat two of the cases. A sender that sends everything it owes at once, as in `long_stall`, does not show the fault.

### Overnight on the GPU

28 to 29 December 2026, RTX 4070 Ti, 1080p59.94 with NVENC, both engines in random order. Twenty cases: senders that hang, slow down, or lose sound frames, and clocks that jump.

| | Before | After |
|---|---|---|
| Runs with sound and picture together, card with room to spare | 233 of 523 | 523 of 523 |
| The same, with four other programs on air | 90 of 199 | 199 of 199 |
| Worst distance between sound and picture | 103 ms | 13 ms |
| Longest silence | 9.8 s | 1.8 s |

Before, the same 11 cases failed in every run, and the other 9 never did. The silence that remains is the hang itself.

The new engine alone, in the same night:

- Five programs for 5 h 44 min, checked by another machine, with a fault every 5 min: 68 of 68 recovered within 1 s, no problem found.
- Senders with clocks 100 ppm fast and slow for 2 h 52 min: sound and picture stayed within 18 ms.
- The short scenarios of `tests/e2e/run.py`, ten rounds: 310 of 311 runs passed.

**The one failure** was `bad_network`, with one missing SRT packet. It comes from the end of the test, not from the change: a packet lost just before the engine is told to stop has nobody left to send it again. With 6% loss, both engines failed 1 of 16 runs, and every gap was in the last 0.1 s of the recording.

Not measured: long clock drift of real equipment.

## Before 0.3.0

RTX 4070 Ti, 29 and 30 December 2026.

| Test | Result |
|---|---|
| 295 runs of the failure scenarios: sender, network, destination, encoder, and process | All passed |
| Five programs, sent and recorded by another container, with a failure every 5 min | 4 h 23 min without a problem, until the test was ended by hand |
| Four and eight programs with 16 channels each, a different order in each, changed on air | 5 random orders of each, every recording passed channel by channel |
| Senders with a clock 100 ppm fast and slow, 1 h 58 min | Sound −16.2 to +8.6 ms from the picture |

Twenty cases of hangs, delays, and clock jumps, 24 or 25 runs of each per version:

| | Code before the fixes | Code with the fixes |
|---|---|---|
| Cases where a run failed | 11, in every run | 0 |
| Farthest that sound was from the picture | 103 ms | 12 ms |
| Longest time to settle | 18 s | Settled at the first mark |
| Longest silence | 9.8 s | 1.8 s |

**This was not the code of the release.** The battery ran on the revision `test: measure how many programs one card carries`. About 14 fixes came after it, from another review: requests for keyframes, alarms, the state on disk, and the way the engine ends. The release passed the unit tests, and the end-to-end tests of CI with software encoders.

The release itself ran on the card in the next night: see [the released image](#the-released-030-image-on-the-card).

## The released 0.3.0 image on the card

RTX 4070 Ti, night of 30 to 31 December 2026, with the published image `ghcr.io/otisrib64/broadcast-multiencoder:0.3.0`.

| Test | Result |
|---|---|
| `hanging_encoder`, `stuck_encoder`, `uneven_sender`, `uneven_track`, `baseline_progressive`, each alone on the card | 12 of 12 each |
| Five programs, sent and recorded by another container, for 6 h 07 min | 3401 one-minute recordings, all passed |
| One failure every 5 min in program 1: sender lost, receiver lost, sender hung | 73 of 73 recovered |
| All 42 end-to-end scenarios in turn, next to the five programs | 986 runs, all passed |
| Memory from the first minutes to the end | 4 to 6 MB more in the four programs without failures; 610 to 662 MB in the one with failures |

Encoder use was 61% (median) and 91% (highest), with up to 11 sessions, and the card stayed at 51 °C or less. The four programs without failures dropped no input frame.

Senders and receivers were software, in the same machine, with a test signal. A real contribution encoder, a real network, and a platform for hours are still to be tried, off air first.

## 0.3.1 on the card

RTX 4070 Ti, 31 December 2026. The engine of 0.3.1 over the published 0.3.0 image, first without and then with the new scaling filter.

| Test | Without the new filter | As released |
|---|---|---|
| `hanging_encoder`, `stuck_encoder`, `uneven_sender`, `uneven_track`, `baseline_progressive`, 12 times each, alone on the card | 60 of 60 | 60 of 60 |
| Five programs, sent and recorded by another container | 1 h 57 min | 0 h 58 min |
| One-minute recordings that passed | all 1078 | all 526 |
| Failures caused in program 1, and recovered | 23 of 23 | 11 of 11 |
| End-to-end scenarios next to the five programs | 314 runs, all passed | 152 runs, all passed |
| Highest encoder use and temperature | 89%, 51 °C | 86%, 48 °C |

This is much shorter than the night of 0.3.0. Senders and receivers were software, in the same machine.

## Less CPU in the next version

### One program, many destinations

Ryzen 7 2700X and RTX 2080 Ti, 1 and 2 January 2027, `bench/fanout_cost.py`. One 1080p59.94 program with 16 channels, one H.264 encode, and eight stereo AAC tracks for each SRT destination. Three rounds, 0.3.1 and the new engine in turn, 12 s each. Each number is the median, in CPU cores:

| Destinations | Same mix, 0.3.1 | Same mix, new | Different mixes, 0.3.1 | Different mixes, new |
|---|---|---|---|---|
| 4 | 2.0 | 0.5 | 2.1 | 1.1 |
| 8 | 3.1 | 0.6 | 3.1 | 1.9 |
| 16 | 5.6 | 0.8 | 5.4 | 3.3 |
| 32 | 11.1 | 1.3 | 10.8 | 6.2 |

Engines, senders, and receivers shared the machine. With 32 destinations, 0.3.1 lost some of them in two of its six runs, one with each kind of mix, because the machine had no CPU left. Those two runs are out of the medians. The new engine kept every destination in all its runs.

### Five programs on the RTX 4070 Ti

The production images, built from `docker/Dockerfile.engine`, 2 January 2027. Five different programs, each with one SRT and one RTMP destination, sent and recorded by another container. Three rounds of 60 s for each version, in turn. Mean of the three:

| Five programs together | 0.3.1 | New |
|---|---|---|
| CPU | 1.80 cores | 0.81 cores |
| Memory | 3140 MB | 1910 MB |
| Graphics card memory | 2579 MB | 1755 MB |
| Graphics processor in use | 16.7% | 2.9% |
| Encoder in use | 52.5% | 52.6% |

### The night

RTX 4070 Ti, 2 January 2027, the same production image as above.

| Test | Result |
|---|---|
| Five programs, sent and recorded by another container, for 9 h 43 min | 5428 one-minute recordings, all passed |
| One failure every 5 min in program 1: sender lost, receiver lost, sender hung | 116 of 116 recovered, in 0.6 s or less after the peer came back |
| Input frames dropped in the four programs without failures | 0 |
| All end-to-end scenarios in turn, next to the five programs | 1605 runs, 1603 passed |
| Memory from the first minutes to the end | 5 to 9 MB more in the four programs without failures; 350 to 370 MB in the one with failures |

Encoder use was 61% (median) and 88% (highest), and the card stayed at 51 °C or less.

**The two runs that failed:**

- `av1_and_h265` read the sound of the AV1 recording 19.3 ms late, with a limit of 16.7 ms. Repeated with the whole recording kept, a run that reads 18.3 ms reads 6 to 7 ms before the test cuts the MP4 file. The cut moves the picture, not the engine: cut at 12 points, that recording reads from 7.3 to 20.0 ms as MP4, and 6.0 ms every time as Matroska. The test now cuts to Matroska, with the same limit.
- `uneven_track` read a pace 53 ms uneven with the output buffer on, with a limit of 40 ms. The engine had released every unit with at least 104 ms to spare. Both versions then ran side by side for 15 min, in 144 windows of 6 s each. 143 windows read 21 or 22 ms in both. The highest was 32 ms in 0.3.1 and 33 ms in the new one. The cause of that one reading is not known.

Senders and receivers were software, in the same machine, with a test signal.

## Memory after reconnections

An earlier 8 h run recovered 48 of 48 failures, but the engine that had them grew from 569 to 690 MB.

**The memory growth was real.** The C library kept the frames of every closed input session. The engine now returns that memory after each session. Same machine, with a failure every 30 s:

| Engine with 38 failures in 22 min | Start | End |
|---|---|---|
| Before the fix | 564 MB | 689 MB |
| After the fix | 565 MB | 606 MB |

That run also reported five sync problems, about 12 s each. They came from the tool itself: it had cut the recording between a flash and its beep. It now ignores the pairs at the cuts.

## Picture quality

`bench/e4_picture_quality.sh`, two public clips (`crowd_run`, `touchdown_pass`). The reference is FFmpeg's NVENC with OBS defaults, not a capture from OBS.

| Clip and bitrate | Engine: VMAF / XPSNR | OBS-like: VMAF / XPSNR |
|---|---|---|
| crowd_run, 6 Mbps | 63.8 / 25.8 dB | 61.4 / 26.3 dB |
| crowd_run, 10 Mbps | 77.1 / 28.2 dB | 76.9 / 29.0 dB |
| touchdown_pass, 6 Mbps | 94.0 / 33.8 dB | 93.2 / 34.6 dB |
| touchdown_pass, 10 Mbps | 96.5 / 34.9 dB | 96.2 / 35.8 dB |

The two metrics disagree, so call it a tie. Multipass, adaptive quantization, and lookahead did not improve both at once, so the encoder settings stay as they are.

## Picture quality, next to OBS

<img src="images/quality.svg" width="100%" alt="VMAF, Broadcast Multi-Encoder and OBS Studio. 1080p59.94 at 6 Mbps: H.264 80.2 and 80.1, H.265 81.2 and 81.4, AV1 82.2 and 82.3. 720p59.94 at 3 Mbps: H.264 70.5 and 71.1, H.265 71.4 and 72.1, AV1 72.7 and 73.4. 1080p59.94 at 3 Mbps: H.264 67.2 and 67.4, H.265 72.3 and 72.9, AV1 73.5 and 74.0. 720p59.94 at 1.5 Mbps: H.264 55.6 and 55.7, H.265 58.5 and 59.1, AV1 59.8 and 61.0.">

### A sharper 720p in 0.3.1

31 December 2026. The image 0.3.0, the same image with only the scaling filter changed from bilinear to Catmull-Rom, and OBS Studio 33.0.3, on the same card with the same settings. Each number is the mean of three recordings. Mean VMAF, 0.3.0 → new filter / OBS:

| Format and bitrate | H.264 | H.265 | AV1 |
|---|---|---|---|
| 1080p59.94, 3 Mbps | 67.2 / 67.4 | 72.3 / 72.9 | 73.5 / 74.0 |
| 1080p59.94, 6 Mbps | 80.2 / 80.1 | 81.2 / 81.4 | 82.2 / 82.3 |
| 1080p59.94, 8 Mbps | 83.2 / 83.2 | 83.6 / 83.8 | 84.6 / 84.7 |
| 720p59.94, 1.5 Mbps | 53.6 → 55.6 / 55.7 | 56.4 → 58.5 / 59.1 | 57.8 → 59.8 / 61.0 |
| 720p59.94, 3 Mbps | 68.1 → 70.5 / 71.1 | 69.1 → 71.4 / 72.1 | 70.1 → 72.7 / 73.4 |
| 720p59.94, 4.5 Mbps | 73.8 → 76.0 / 76.7 | 73.8 → 76.0 / 76.7 | 74.9 → 77.3 / 78.2 |
| 720p59.94, 6 Mbps | 76.4 → 78.8 / 79.5 | 76.1 → 78.4 / 79.2 | 77.2 → 79.7 / 80.6 |

- **At 720p the new filter wins in all 12 cases**, by 1.9 to 2.5 points, and by as much in VMAF NEG, which does not reward artificial sharpening. OBS stays 0.1 to 1.2 points ahead.
- **At 1080p nothing is scaled**, so the filter was not measured there, and the rows show 0.3.0 / OBS. The two are at most 0.6 points apart.
- **Four 720p encodes of one program** took 0.65 CPU cores instead of 0.46.

The recordings are new, so the scores differ a little from the tables below.

### 27 December

OBS Studio 33.0.3 and the development image of [#23](https://github.com/otisrib64/broadcast-multiencoder/pull/23) encoded the same video on the same RTX 4070 Ti: CBR, preset `p5`, tune `hq`, two B-frames, a keyframe every 2 s. Mean [VMAF](https://github.com/Netflix/vmaf) (`vmaf_v0.6.1`), this project / OBS:

| Format and bitrate | H.264 | H.265 | AV1 |
|---|---|---|---|
| 1080p59.94, 3 Mbps | 68.9 / 67.9 | 72.7 / 73.5 | 74.1 / 74.6 |
| 1080p59.94, 4.5 Mbps | 76.6 / 76.6 | 78.8 / 79.4 | 79.8 / 80.1 |
| 1080p59.94, 6 Mbps | 81.0 / 80.9 | 81.9 / 82.2 | 82.9 / 83.0 |
| 1080p59.94, 8 Mbps | 84.0 / 84.0 | 84.2 / 84.5 | 85.4 / 85.5 |
| 1080p59.94, 12 Mbps | 87.4 / 87.2 | - | - |
| 720p59.94, 3 Mbps | 68.7 / 71.7 | 69.7 / 72.9 | 70.8 / 73.8 |
| 720p59.94, 4.5 Mbps | 74.5 / 77.4 | - | - |

- **1080p is a tie.** Presets `p1` to `p7`, zero to four B-frames, lookahead, and low latency stay within 1 point too, except H.264 with three or four B-frames, where this project is 1.2 points ahead.
- **At 720p OBS was about 3 points ahead.** The likely cause was the filter that shrinks the picture: bilinear here, bicubic in OBS. [Changed in 0.3.1](#a-sharper-720p-in-031).
- With adaptive quantization and multipass on, OBS scored 0.7 to 4.8 points lower in H.264, and moved less than 1 point in H.265 and AV1.

### Low bitrates

28 December 2026, same video, card, and settings, on the image that became [#23](https://github.com/otisrib64/broadcast-multiencoder/pull/23). VMAF, this project / OBS:

| Format and bitrate | H.264 | H.265 | AV1 |
|---|---|---|---|
| 1080p59.94, 0.5 Mbps (not held) | 30.1 / 30.6 | 36.6 / 35.3 | 39.2 / 37.4 |
| 1080p59.94, 1 Mbps | 33.5 / 33.1 | 47.1 / 48.5 | 47.9 / 48.6 |
| 1080p59.94, 1.5 Mbps | 44.7 / 48.0 | 58.3 / 59.0 | 59.8 / 59.9 |
| 1080p59.94, 2 Mbps | 56.2 / 56.7 | 65.1 / 65.8 | 66.2 / 66.9 |
| 1080p59.94, 3 Mbps | 67.9 / 67.9 | 72.9 / 73.4 | 74.2 / 74.6 |
| 720p59.94, 0.5 Mbps | 20.0 / 22.0 | 32.4 / 35.0 | 31.5 / 34.2 |
| 720p59.94, 1 Mbps | 42.5 / 43.6 | 48.0 / 52.1 | 49.1 / 52.3 |
| 720p59.94, 1.5 Mbps | 54.1 / 55.1 | 56.9 / 58.4 | 58.3 / 61.4 |
| 720p59.94, 2 Mbps | 60.9 / 64.0 | 63.2 / 66.6 | 64.0 / 67.3 |

- **1080p stays close to a tie**, within 2 points, except H.264 at 1.5 Mbps, where OBS is 3.3 points ahead.
- **At 720p OBS leads everywhere**, by 1 to 4 points.
- **The card does not go down to 0.5 Mbps at 1080p.** Both programs spent about 1 Mbps in H.264 and 0.75 Mbps in H.265 and AV1. In H.264 at 1 Mbps this project also went over, to 1.17 Mbps, against 1.06 in OBS. In the other rows both stayed within 9% of the bitrate asked for.
- Four of these cases were recorded three more times on each side. The score of one case moved by up to 1.2 points.

The source has 960 pictures in eight scenes of 2 s: two from Big Buck Bunny, the public test clips RitualDance, TunnelFlag, CrowdRun, and WorldCup, one of generated patterns, and one still. All in 8-bit 4:2:0. Every picture carries a number, so each one was compared with its own original. The 720p outputs were scaled back to 1080p before scoring. The scripts for this test are not in the repository yet. One short source on one card does not settle the matter: [send your own numbers](https://github.com/otisrib64/broadcast-multiencoder/issues/new?template=hardware.yml).

## Network

Loss, jitter, reordering, and cuts on both sides of the engine (`tests/e2e/bad_network.py`), 1080p59.94 at 8 Mbps.

| Network | 200 ms input, 120 ms output window | 400 ms on both |
|---|---|---|
| 20–40 ms round trip, 1% and 5% loss | clean | — |
| Cuts of 60 and 100 ms every 5 s | clean | — |
| Cuts of 300 ms every 5 s | output clean, 8 input frames lost | — |
| 20–40 ms round trip, 10% loss | output damaged | clean |
| 20–40 ms round trip, 20% loss | output damaged | clean |
| 10–90 ms round trip (40 ms jitter), 2% loss | output damaged | clean |
| 90–110 ms round trip, 2% loss | output damaged | clean |

The rule that follows: **SRT window of at least 4 round trips** ([outputs](outputs-srt-rtmp.md#choosing-the-srt-window)).

## 26.5 h clock wrap

MPEG-TS clocks have 33 bits and wrap every 26.5 h. Both directions were forced to wrap in the middle of a test instead of waiting for it, with no error, gap, or sync change:

- Input: permanent scenario `clock_rollover`.
- Output: one run with the engine's timeline moved forward. The first wrap comes after about 25.5 h, because the muxer starts its clock at 1 h.

## CPU

CPU only, Linux VM with 8 virtual cores (arm64) on a laptop, GStreamer 1.28. Use them to compare versions, not to size a server.

| Measurement | Result |
|---|---|
| Latency, source to decoded output, 1080p59.94 | 725 ms (OpenH264), 708 ms (x264), of which 320 ms are SRT windows |
| A/V sync error added by the engine | under 1 frame, progressive and interlaced: within ±9 ms in the runs with the recorded feed, which itself measures 0 ms. It is constant within a connection and changes between connections, because of frame locking. The live test sender is itself 4.6 to 8.2 ms off, which explains a bias first blamed on the engine |
| Input lost and replaced | no video frame or AAC unit missing in the output; slate 1.22 s after the kill (configured 1 s) |
| RTMP server killed / frozen | detected in 0.05 s / 9 s; SRT output unaffected |
| SRT output muxrate | 8000 kbps constant; PCR interval at most 40 ms |
| Four engines at 1080p59.94 (OpenH264) | 0.5–0.75 core and about 255 MB each; no dropped frame |
| One engine for 5 min | no dropped frame; memory 234 → 238 MB; descriptors constant |
| Four engines for 5 min | stable for almost 4 min, then the fanless laptop could not sustain real time and all four dropped frames together |
| CPU overload for 10 s | frames dropped during it, normal again about 2 s after; memory stops at the queue limit (about +300 MB) |
| Production image | 243 MB (58 MB compressed) |

Reproduce with `tests/e2e/run.py` and `tests/e2e/bench.py` in the QA image. **Keep the machine otherwise idle**: a test source that falls behind real time looks exactly like an engine that drops frames.
