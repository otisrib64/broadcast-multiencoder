# Research: Inputs

Legend: **[P]** proven · **[E]** expected · **[O]** open

Baseline: GStreamer **1.28.x** (latest observed stable tag: 1.28.8) and `gst-plugins-rs`.

## SRT (current priority)

- Elements: `srtsrc` (`gst-plugins-bad`) → `tsdemux` → `decodebin`/parsers. [P: elements exist]
- Audio in MPEG-TS: AAC (ADTS/LATM), MP2, AC-3/E-AC-3, SMPTE 302M PCM (up to 8 channels per PID, **pairs**), Opus. 16 channels arrive either as **multiple PIDs** (8× stereo, 2× 8ch, …) or as a single multichannel AAC stream depending on the sender. [E]
- Each program needs an explicit **input map** declaring which PID/channel maps to which discrete program channel `1..16`. Otherwise channel order depends on PID discovery order. [E → validated in Stage 4]
- Video: H.264/HEVC; 1080i arrives as interlaced frames (`interlace-mode=interleaved` or `mixed`, `field-order`). Decoding preserves these flags. [E]
- Dependencies: `libsrt` (MPL-2.0). No specialized hardware required.
- Limitations: SRT latency (`latency`) adds directly to end-to-end delay; packet loss beyond the ARQ window produces corrupted frames rather than an "input loss" event.

## SDI DeckLink (next priority)

- `decklinkaudiosrc` supports `channels={8,16}` with `channel-mask=(bitmask)0` (**discrete, non-positional**). [P: `subprojects/gst-plugins-bad/sys/decklink/gstdecklinkaudiosrc.cpp:81`]
- `decklinkvideosrc` with `mode=1080i5994` / `1080p5994`; delivers `interlace-mode`, `field-order`, and timecode. [E]
- Video and audio from the same device share the capture card's hardware clock (`decklinkvideosrc` provides the pipeline clock). [E]
- Dependencies: **Blackmagic Desktop Video** driver on the host (kernel module) + `libDeckLinkAPI.so` libraries bind-mounted into the container; device nodes live at `/dev/blackmagic/*`. The SDK is proprietary and must not be baked into public images. [E]
- Candidate cards: DeckLink SDI Micro, Duo 2, Quad 2, 8K Pro (multi-input cards). All current models carry 16 embedded SDI audio channels. [O: verify per model against Blackmagic documentation]

## NDI

- `ndisrc` / `ndisrcdemux` (`gst-plugins-rs`). NDI delivers planar float audio with N **non-positional** channels; 16 channels are supported by the protocol. [E]
- Dependency: **NDI SDK/runtime** (proprietary Vizrt/NDI license), loaded dynamically at runtime (`libndi.so.6`). Do not redistribute inside the image without reviewing license terms. [O]
- mDNS discovery: inside containers, requires `network_mode: host` or an NDI Discovery Server.

## OMT (Open Media Transport)

- Open protocol, **MIT licensed** (`libomt`/`libomtnet`). [E: [cyomtlib](https://pypi.org/project/cyomtlib/), [gitea.com/omt](https://gitea.com/omt/.profile)]
- No known native GStreamer element. 2025 FFmpeg patches exist (`libomt`). [E: [ffmpeg-devel](https://ffmpeg.org/pipermail/ffmpeg-devel/2025-August/347764.html)]
- On Linux, upstream `libomt` aborts the process if `avahi-daemon` is not running (per `cyomtlib`). [E]
- Likely integration path: custom `appsrc` + `libomt` wrapper or ingest via FFmpeg. [O: assess maturity and maintenance before adopting]

## Broadcast formats

| Format | Video | Requirements to preserve |
|---|---|---|
| 1080p59.94 | 1920×1080, `60000/1001` | Timestamps derived from the input clock; no implicit `videorate` |
| 1080i59.94 | 1920×1080, `30000/1001` frames (`60000/1001` fields), TFF on SDI | `interlace-mode=interleaved, field-order=top-field-first`; interlaced encode (PAFF/MBAFF) **or** explicit configured deinterlace (`deinterlace`/`yadif`) |
| Color | BT.709, limited range (16–235) | `colorimetry=bt709` propagated through to encoder VUI; no full-range conversion |

**Note:** NVENC field-encoding support depends on the GPU generation (`NV_ENC_CAPS_SUPPORT_FIELD_ENCODING` capability). [O: verify on target host]
