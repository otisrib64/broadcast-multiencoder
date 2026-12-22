# Risks, Open Items, and Limitations

Updated 2026-10-29.

## Blocking open items

| # | Open item | Blocks | Action |
|---|---|---|---|
| P1 | **No Linux host with NVIDIA GPU available** | Stages 3N–8N, 10; any claim about NVENC, concurrent sessions, VRAM, or quality vs. OBS | Select target hardware (GeForce caps at 8 concurrent sessions per system; workstation/datacenter GPUs have no artificial cap) |
| P2 | 16-channel layout accepted by the real SRT receiver | Stage 6 acceptance | Identify the target receiver (vMix, hardware decoder, another encoder) and test directly |
| P3 | DeckLink capture card for SDI input | SDI input | Choose card model; install Desktop Video driver on host |

## Technical risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| GStreamer NVENC visual quality trails OBS due to parameter differences | Medium | High | Replicate OBS encoder parameters exactly; measure VMAF; if insufficient, evaluate `nvcudah264enc` or a custom `libavcodec` encoder |
| Field encoding (1080i) unavailable on the chosen GPU's NVENC generation | Medium | Medium | Explicit configurable deinterlacing, or 1080p output |
| `fallbackswitch` exhibits unexpected behavior with live sources and 16 channels | Low | High | Dedicated proof (Stage 8); fallback option using `input-selector` + custom watchdog |
| Destination reconnection disrupts the pipeline (blocked `tee`) | Medium | High | Isolated per-destination pipeline/bin with leaky `queue`; isolated failure test (Stage 6) |
| RTMP receivers / platforms reject multichannel AAC | High | Low | RTMP always uses stereo per destination (by design) |
| Audio drift on SRT sources with differing clocks | Medium | High | Measure in Stage 4; explicit `audiorate`/resampling if needed |
| SDK licenses (DeckLink, NDI) prohibit bundling into published images | Certain | Low | Bind-mount from the host; document clearly |
| `fallbackswitch` (`gst-plugins-rs`) is **not packaged in Debian trixie** | Certain | Medium | Dedicated `cargo` build stage in the Dockerfile pinned to a fixed tag/commit |
| Mac Docker VM (~1 GB RAM) constrains CPU proofs | High | Low | Keep proof runs short; increase OrbStack memory allocation when needed |

## Known limitations (by design)

- RTMP: one stereo AAC mix per destination.
- First release has no panel preview, scenes, overlays, browser source, or scripting.
- No per-GPU encoding capacity is promised before running real benchmarks.
