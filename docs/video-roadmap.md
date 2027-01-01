# Video engineering and qualification plan

Intended for video engineers; see the [glossary](glossary.md) for core broadcast terms.

The reference path is limited-range BT.709 SDR, 8-bit 4:2:0. Every new path must pass the reference regression suite alongside it. [Measured results](measurements.md) apply only to the machines, formats and durations listed there.

## Operational priorities

| Priority | Path | Acceptance evidence |
|---|---|---|
| P0 | 1080p59.94 (60000/1001) and 1080i with 60000/1001 fields/s to progressive | Decode both ends, compare field order and motion, verify A/V markers, cadence and continuity through input and destination failures |
| P0 | H.264 over SRT and RTMP, HEVC over SRT | Test every transport and receiver combination below separately |
| P1 | HEVC and AV1 over Enhanced RTMP, AV1 over SRT | Decode on independent receivers, test reconnect and qualify long runs |
| P1 | Exact 1080p60, 3840×2160 UHD, 4:2:2, native field output | Record negotiated format and decoded result, resource margin and latency under load |
| P2 | Rate conversion, 10-bit, BT.2020, HLG and PQ | Establish reproducible reference conversions and a latency budget |
| P2 / P3 | SD study and later PAL/NTSC conversion | Validate aspect, color, fields and cadence together |
| Highest long-term | Universal conversion | Compose only qualified operations and report unsupported combinations before starting a stream |

## What a profile costs today

The SRT ingest decodes and normalizes the picture to a shared program canvas. The first used encoder determines the raw format, NV12 for NVENC or I420 for CPU. Both are 8-bit 4:2:0. The picture switch runs at program cadence. Each referenced profile gets one queue, scaling, videorate, caps filter, encoder, parser and sink. Between NVDEC and NVENC the picture stays on the card. Destinations using the same profile ID share encoded video. Two IDs with identical parameters still cost two encodes. Every profile currently shares the program's interlace policy. [Encoder branches](../crates/engine/src/program/pipeline/branches.rs) and [encoder selection](../crates/engine/src/program/encoder.rs)

- **Scaling** uses GStreamer videoscale. On the Linux 1.28.2 build, the default is two-tap bilinear; the engine asks for Catmull-Rom since 0.3.1. A matching raster can pass through. Scaling blends neighbors, softens fine detail and can alias on reduction. Compare bilinear with Lanczos and a GPU scaler on zone plates, text and moving grass. Measure ringing, aliasing, CPU and transfer time. On the card, our own scaler gives the same bytes as videoscale and runs after rate reduction. On the processor, scaling runs before it, so discarded pictures may already have been scaled. [videoscale](https://gstreamer.freedesktop.org/documentation/videoconvertscale/videoscale.html)
- **Timing** has two stages. FrameLock assigns each received PTS to a program slot with hysteresis. A second frame in an occupied slot slips, while the picture switch holds a missing picture. Per-profile videorate then drops or duplicates frames to match output timestamps. It uses no motion estimation. Sampling is cheap relative to encoding, but buffering, additional encoded pictures and memory traffic cost time. Measure actual lookahead and end-to-end delay. [FrameLock](../crates/engine/src/program/timeline.rs) and [videorate](https://gstreamer.freedesktop.org/documentation/videorate/)
- **Capacity** scales with pixel rate, copies, profile count and codec settings. UHD has four times the pixels of HD. At 60 fps one raw pass at 8-bit 4:2:0 is about 187 MB/s for 1080p and 746 MB/s for UHD. UHD 4:2:2 stored in 16-bit containers uses about 1.99 GB/s per pass. A read and write double that traffic before stride and extra buffers. These are arithmetic estimates. Benchmark 1, 2 and 4 profiles, then multiple programs, logging CPU, RSS, PCIe, VRAM, NVDEC/NVENC use, dropped frames, queue depth, p50/p95/p99 latency and recovery. Compare against identical input, GOP and bitrate using VMAF, XPSNR and visual inspection.

Input configuration recognizes 1280×720, 1920×1080 and 3840×2160 progressive at the eight nominal rates below, plus the three 1080i modes. Output dimensions and rational rates are specified per profile and still require successful negotiation and receiver tests. The current scaling branch uses system memory. NVENC acceleration covers encoding. Isolate scaler latency by comparing identical profiles with and without resizing. [Format parser](../crates/core/src/media.rs)

## Cadence and fields

Keep exact rational rates through negotiation, timestamps and tests. Use moving counters and audio markers for at least one full cadence cycle, then multiple hours for drift. Inspect PTS/DTS and field flags separately from visible motion. [ITU-R BT.709](https://www.itu.int/rec/R-REC-BT.709/en)

| Family | Test inputs and outputs | Check |
|---|---|---|
| Fractional | 24000/1001, 30000/1001, 60000/1001 | 59.94 to 29.97 takes every other picture. 23.976 to 59.94 alternates two and three presentations |
| Integer | 24, 25, 30, 50, 60 | 50 to 25 and 60 to 30 are exact halves. Check 24 to 60 for 2:3 judder |
| Mixed | 59.94 ↔ 60, 50 ↔ 59.94, 25 ↔ 29.97 | 59.94 to 60 repeats roughly once every 16.68 s. The reverse drops. 50 to 59.94 needs uneven spacing, most visible on pans |
| High frame rate study | 100, 120000/1001 and 120 progressive | Separate capability probes for UHD devices, decoders and links before expanding the parser |
| Interlaced | 1080i50, 1080i59.94 and 1080i60 | 25, 30000/1001 and 30 frame pairs/s. Preserve the two distinct field instants. Identify PsF and telecine separately |

The current SRT deinterlacer requests all fields. The installed default is linear spatial interpolation, producing one picture per field. Compare against motion-adaptive processing with diagonal motion and scrolling text. Check TFF and BFF with a field counter. Reversing order produces backward motion. Weaving moving fields produces combing. The x264 test path can preserve an interlaced input at its original raster and rate. Production NVENC on the tested 4070 Ti cannot. Progressive to interlaced requires selecting alternating lines from distinct successive instants, field-aware filtering, correct chroma siting, codec signaling and a real receiver. [Raster validation](../crates/core/src/config/validation.rs) and [deinterlace](https://gstreamer.freedesktop.org/documentation/deinterlace/)

Transporting compressed interlaced pictures requires correct field coding and signaling. Physical SDI output would additionally require a playback device, scheduled frames, embedded audio and reference timing. The current DeckLink path captures only.

Keep sound on the program clock at 48 kHz. Rate conversion preserves duration. Do not retag 59.94 as 60, which changes duration by about 3.6 seconds per hour. Budget extra video processing against audio delay, verify with flashes and beeps. Future motion interpolation needs neighboring pictures, scene-cut detection and an explicit latency limit. Inspect occlusions, graphics and ball trajectories before enabling it.

For SD, test 720×480i59.94 and 720×576i50 with BT.601, clean aperture and non-square pixels for both 4:3 and anamorphic 16:9. Verify field dominance from the source. Deinterlace to field cadence, convert color, scale and convert time before re-interlacing if required. PAL/NTSC conversion also needs motion and audio-duration checks. [ITU-R BT.601](https://www.itu.int/rec/r-rec-bt.601/)

## Codec and receiver matrix

| Path | Current boundary | Qualification |
|---|---|---|
| H.264 over SRT and RTMP | CPU or NVENC, MPEG-TS or classic FLV | Reference FFmpeg/GStreamer decode, hardware SRT receiver, live platform and reconnect |
| HEVC over SRT | NVENC, byte stream in TS | Verify VPS/SPS/PPS, profile, level, B-frame timestamps and hardware restart |
| HEVC over Enhanced RTMP | NVENC, enhanced FLV tags | Inspect hvc1, sequence headers, composition offsets and first keyframe after reconnect |
| AV1 over Enhanced RTMP | NVENC, AV1 OBUs | Check av01, sequence headers, MediaMTX, independent decode and a private platform test. YouTube requires at least two tile columns at UHD and above |
| AV1 over SRT | Engine rejects it. GStreamer 1.28.2 mpegtsmux advertises OBU stream with frame alignment, while the engine emits temporal units | Prototype a parser boundary. The AOMedia binding is a working draft dated 25 March 2026. Verify AV01 registration, descriptor version, PES timing, random access, actual demux and decode on each target. Keep disabled until interoperable |

Test both a software receiver and the named hardware model with its exact firmware. Record encoder, decoder, driver, muxer, pixel format, profile, level, bit depth, latency, failure injection and decoded result. SRT transports bytes. Codec support depends on the container, demuxer and decoder. A platform can accept a codec yet reject a particular profile. [GStreamer TS muxer](https://gstreamer.freedesktop.org/documentation/mpegtsmux/mpegtsmux.html), [AOMedia AV1 carriage](https://aomediacodec.github.io/av1-mpeg2-ts/) and [YouTube ingest](https://support.google.com/youtube/answer/2853702?hl=en)

## Blackwell and professional 4:2:2

Use a full Google Compute Engine G4 instance (`g4-standard-48`, one GPU with 96 GB) with RTX PRO 6000 Blackwell Server Edition as the first rental candidate. Check zone, quota, capacity, driver and exposure of encode/decode engines before reserving time. A B200 has NVDEC but lacks NVENC. Verify the actual device using nvidia-smi, enumerate encoder capabilities and inspect installed GStreamer sink caps. Test native H.264 and HEVC 4:2:2 at 8 and 10 bits, then H.264 field encoding separately. Check decoder support for the exact field coding mode, especially MBAFF. Test AV1 independently. [Google G4](https://docs.cloud.google.com/compute/docs/gpus), [zones](https://docs.cloud.google.com/compute/docs/regions-zones/gpu-regions-zones), [NVIDIA SDK](https://developer.nvidia.com/blog/nvidia-video-codec-sdk-13-0-powered-by-nvidia-blackwell/) and [NVIDIA device differences](https://docs.nvidia.com/dynamo/dev/video-understanding/video-decoding)

Start with native 4:2:2 bars and moving colored text. Preserve chroma vertically through capture, decode, compositor, freeze, scale, encoder and receiver. Inspect NV16 or P210 negotiation where supported. The existing canvas and H.264 High profile restriction must change before qualification. A final upsample cannot restore chroma lost at ingest. Verify decoded chroma and depth with ffprobe and plane comparisons, including mixed 4:2:0 and 4:2:2 destinations. Measure device copies and retain the existing SDR reference.

## HDR and universal conversion

1. Represent raster, sample aspect, field order, rational rate, bit depth, chroma location, range, matrix, primaries, transfer, metadata and memory domain at every boundary. Reject impossible paths before going live.
2. Qualify direct 10-bit preservation first. Test BT.2020 primaries with HLG (scene-relative) then PQ (absolute display luminance). Preserve range, VUI and relevant mastering display, MaxCLL and MaxFALL metadata through encode, mux and receiver. Recompute or clear invalid metadata after transformations. Check gradients and highlights on calibrated displays. [BT.2100](https://www.itu.int/rec/R-REC-BT.2100/en) and [HDR operations](https://www.itu.int/dms_pub/itu-r/opb/rep/R-REP-BT.2408-5-2022-PDF-E.pdf)
3. For HDR to SDR, define target white, highlight roll-off, gamut mapping to BT.709, transfer and dithering. For SDR to HDR, define reference white and graphics treatment, then map into the target gamut and transfer. Validate skin, superwhites, logos and saturated colors. A transfer tag alone cannot perform either conversion.
4. Plan compatible stages from source to each profile. Share decode and lossless common stages, branch before any irreversible precision or temporal loss. Choose field handling, temporal sampling, spatial filtering, color transforms, quantization and encoding based on negotiated inputs and latency. Reuse identical intermediates only with bounded queues and isolated backpressure. Record the selected path and measured delay. Keep the current fast path for matching formats.
