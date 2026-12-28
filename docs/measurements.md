# Measurements

December 2026, GStreamer 1.28.2. GPU: NVIDIA RTX 4070 Ti, driver 620.70. Unless a section says otherwise, every number comes from a tool in this repository, so you can [repeat it](../bench/README.md) on your hardware.

**Not measured:** a real SRT receiver, any other GPU, and DeckLink.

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

One container per engine, 14 CPU threads, 20 s each, same settings (`p5`, `hq`, two B-frames):

| Engines | Encoder load | Frames dropped |
|---|---|---|
| 8 | 80% | 0 |
| 10 | 99% | 0 |
| 11 | 100% | 161 to 315 in each engine |
| 12 | 100% | about 1000 in each engine |

**Plan for 8.** Ten fit with no room left, and one more damages all of them.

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

27 December 2026. OBS Studio 33.0.3 and the development image of [#23](https://github.com/otisrib64/broadcast-multiencoder/pull/23) encoded the same video on the same RTX 4070 Ti: CBR, preset `p5`, tune `hq`, two B-frames, a keyframe every 2 s. Mean [VMAF](https://github.com/Netflix/vmaf) (`vmaf_v0.6.1`), this project / OBS:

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
- **At 720p OBS is about 3 points ahead.** The likely cause is the filter that shrinks the picture: bilinear here, bicubic in OBS.
- With adaptive quantization and multipass on, OBS scored 0.7 to 4.8 points lower in H.264, and moved less than 1 point in H.265 and AV1.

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
