# Measurements

December 2026, GStreamer 1.28.2. GPU: NVIDIA RTX 4070 Ti, driver 620.70. Every number comes from a tool in this repository, so you can [repeat it](../bench/README.md) on your hardware.

**Not measured:** a full day, a real SRT receiver, any other GPU, and DeckLink.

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

## Eight hours with failures

Four engines from the production image, 8 h, live senders. One sender was exact, one 100 ppm fast, one 100 ppm slow. The fourth engine had a failure every 10 min: sender killed or frozen, RTMP server killed or frozen.

| | Result |
|---|---|
| Frames dropped by the engines | 0 |
| Output segments checked for gaps and backward timestamps | 1920, all clean |
| Failures recovered | 48 of 48: new sender on air in 3.1–4.2 s, RTMP back 0.5–0.7 s after its server |
| A/V sync, exact sender | +1.8 to +2.8 ms |
| A/V sync, ±100 ppm senders | −17.2 to +9.5 ms. One frame is 16.7 ms, and the picture slips one about every 167 s to follow the sender |
| Memory, engines without failures | 566–569 → 570–571 MB |
| Memory, engine with failures | 569 → 690 MB (fixed since, see below) |
| File descriptors | constant |
| GPU | encoder 39% (peak 49%), 51 W, at most 46 °C |

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/soak-sync-dark.svg">
  <img src="images/soak-sync-light.svg" alt="A/V sync of four engines over eight hours: every measurement stays between -17.2 and +9.5 ms">
</picture>

**The memory growth was real.** The C library kept the frames of every closed input session. The engine now returns that memory after each session. Same machine, with a failure every 30 s:

| Engine with 38 failures in 22 min | Start | End |
|---|---|---|
| Before the fix | 564 MB | 689 MB |
| After the fix | 565 MB | 606 MB |

The tool also reported five sync problems, about 12 s each. They came from the tool itself: it had cut the recording between a flash and its beep. It now ignores the pairs at the cuts.

## Picture quality

`bench/e4_picture_quality.sh`, two public clips (`crowd_run`, `touchdown_pass`). The reference is FFmpeg's NVENC with OBS defaults, not a capture from OBS.

| Clip and bitrate | Engine: VMAF / XPSNR | OBS-like: VMAF / XPSNR |
|---|---|---|
| crowd_run, 6 Mbps | 63.8 / 25.8 dB | 61.4 / 26.3 dB |
| crowd_run, 10 Mbps | 77.1 / 28.2 dB | 76.9 / 29.0 dB |
| touchdown_pass, 6 Mbps | 94.0 / 33.8 dB | 93.2 / 34.6 dB |
| touchdown_pass, 10 Mbps | 96.5 / 34.9 dB | 96.2 / 35.8 dB |

The two metrics disagree, so call it a tie. Multipass, adaptive quantization, and lookahead did not improve both at once, so the encoder settings stay as they are.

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
