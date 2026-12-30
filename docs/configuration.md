# Configuration

One YAML or JSON file describes one program: one input, its audio channels, and where it goes. Complete examples: [`config/examples/`](../config/examples/).

```bash
bme-engine validate program.yaml   # checks the file
bme-engine plan program.yaml       # prints what would run, as JSON
bme-engine run program.yaml        # goes on air
```

Unknown fields are errors, so a typo never goes on air silently. Set `config_version: 1` at the top level (the only supported schema version). **Secrets never live in this file:** fields ending in `_env` hold the *name* of an environment variable, in capitals. For broadcast term definitions, see the [glossary](glossary.md); for startup rejections, see [Troubleshooting](troubleshooting.md#startup-and-configuration).

## `program`

| Field | Meaning |
|---|---|
| `id` | Used by the API and the metrics |
| `name` | Shown to people |

Program and destination IDs accept ASCII letters, digits, underscores and hyphens.

## `input`

| Field | Values | Meaning |
|---|---|---|
| `type` | `srt`, `decklink` | DeckLink is an experimental SDI capture path |
| `device_number` | zero-based integer | Required for DeckLink. Selects the same sub-device for video and embedded audio. [Routing and requirements](audio-matrix.md#embedded-sdi) |
| `mode` | `listener` (default), `caller` | Wait for the sender, or call it |
| `port_env` | variable name | UDP port, for `listener` |
| `url_env` | variable name | `srt://` address, for `caller` |
| `passphrase_env` | variable name | SRT encryption, 10 to 79 UTF-8 bytes (engine error text says `"characters"`). Without it, anyone who reaches the port can feed the program |
| `latency_ms` | default 300, 0 to 10000 | SRT window passed to `srtsrc`: [at least 4 round trips](outputs-srt-rtmp.md#choosing-the-srt-window) |
| `reserve_ms` | default 150, 100 to 1000 | How late a frame may arrive and still go on air. It costs latency only while part of the input is missing, or with the [output buffer](#output_buffer) on. Raise it for an unsteady sender |
| `video.format` | `1080p5994`, `1080i5994`, `720p5994`, `1080i50`… | What the sender delivers |
| `video.field_order` | `tff` (default), `bff` | Interlaced input only |
| `video.color` | `bt709-limited` | HDR values parse, but the engine refuses them. Full-range and BT.601 input is converted |
| `audio_map` | list | `track` (audio PIDs in ascending order, from 0, including tracks that the engine cannot decode), `channel` (inside the track, from 0), `to` (program channel, from 1) |

The four-program example requires distinct `PGM1_SRT_IN_PASSPHRASE` through `PGM4_SRT_IN_PASSPHRASE` values in the environment. Match each sender and use 10–79 UTF-8 bytes.

## `channels`

Optional names, by channel number: `5: "Commentary PT"`. A program has up to 64 channels.

## `delays`

`video_ms` and `audio_ms`, each from 0 to 10000 (default 0). They can change on air through the [API](api.md) without restarting encoders: lengthening audio inserts silent AAC frames across the gap (video leaves a timestamp gap), and shortening drops units until DTS passes the last sent (video resumes on a keyframe).

## `output_buffer`

Off by default. The encoder normally sends each frame as soon as it is ready, so a late input or a slow moment of the encoder reaches the receiver as a peak of latency. With the buffer on, every frame leaves at a **fixed time** after its timestamp: more latency, always the same.

| Field | Values | Meaning |
|---|---|---|
| `enabled` | `true`, `false` | |
| `ms` | default 50, 20 to 2000 | Room for the encoding time and for moments when the encoder hangs. The input reserve, B-frames, and `lookahead` are added by themselves, so a sender that hangs for less than `input.reserve_ms` is covered too |

A sender that hung for 150 ms made the pace of the output vary by about 195 ms without the buffer and 21 ms with it, on an RTX 4070 Ti. The price is about 0.26 s more latency with the default values; a shorter `reserve_ms` lowers it and protects less. It can change on air through the [API](api.md#output-buffer), which also shows how much of it is in use (measurements skip the first 5 s warm-up). Turning it on or off interrupts sound and picture for about 0.3 s.

It does not cover the network after the encoder: that is the job of the SRT window.

## `contingency`

| Field | Values | Meaning |
|---|---|---|
| `slate` | path to a PNG | Black when absent |
| `failover_confirm_ms` | 100 to 60000 (required) | Time without frames before the slate or freeze |
| `recovery_confirm_ms` | 100 to 60000 (required) | Steady input required at startup and when recovering from slate |
| `recovery` | `automatic`, `manual` (required) | `manual` waits for the operator |
| `audio` | preserve (default), silence | Keep audio or explicitly mute on slate and freeze |
| `freeze.frame` | 1 to 10, default 1 | Count backwards from the latest input frame |
| `freeze.recovery_frames` | 1 to 10, default 5 | Resume on this consecutive frame after loss |

Migration from 0.2.0 requires `freeze: null` and `audio: silence` to keep the original slate and mute policy. Omitting `freeze` freezes the latest picture and preserves sound. See [freeze and recovery](contingency.md#freeze-and-recovery).

## `on_restart`

What the engine does with the destinations when it starts, after a failure or not.

| Value | Meaning |
|---|---|
| `resume` (default) | What was on air comes back by itself |
| `stay_off_air` | Everything waits for `start` |

A destination that the operator stopped stays off air under both ([how](api.md#after-a-restart)).

## `video_profiles`

Each profile is encoded **once**, however many destinations use it.

| Field | Values | Meaning |
|---|---|---|
| `codec` | `h264`, `h265`, `av1` | `h265` and `av1` need `nvenc`. [Which goes where](outputs-srt-rtmp.md#which-codec-goes-where) |
| `encoder` | `nvenc`, `openh264`, `x264` | GPU; CPU; CPU in the test image only (GPL) |
| `resolution` | `1920x1080` | |
| `fps` | `60000/1001` | In **frames**: `1080i59.94` uses `30000/1001` with `interlaced: preserve` (x264) or `60000/1001` with `interlaced: deinterlace` (NVENC/OpenH264) |
| `interlaced` | `preserve`, `deinterlace` | On progressive inputs, `preserve` passes frames through without deinterlacing. 1080i input needs `deinterlace` on `nvenc` and `openh264` ([why](hardware.md#1080i)) |
| `chroma` | `yuv420` | |
| `rate_control` | `cbr`, `vbr` | `x264` and `openh264` accept only `cbr`. `cqp` is refused: it would ignore `bitrate_kbps` |
| `bitrate_kbps` | 1 to 1000000 | Video alone (excludes audio and container overhead) |
| `vbv_buffer_ms` | 100 to 10000 | Default 1000 |
| `gop_frames` | 1 to 600 | Keyframe interval in output frames (caps reconnect wait for the next keyframe) |
| `preset`, `tune` | `p1`–`p7`; `hq`, `ll`, `ull` | Always required, but only NVENC uses them (`p1` fastest to `p7` highest quality; high quality / low latency / ultra-low latency) |
| `bframes`, `lookahead` | default 0; up to 7 and 32 on `nvenc`, 16 and 250 on `x264` | `openh264` accepts neither. A card may take fewer B-frames for `h265`; the engine then ends at the start and says so |

## `destinations`

| Field | Meaning |
|---|---|
| `id` | Used by the API and the metrics |
| `protocol` | `srt`, `rtmp`, or `ertmp` (Enhanced RTMP, for H.265 and AV1) |
| `url_env`, `key_env`, `passphrase_env` | Required `url_env` (SRT URIs without `latency`, `rcvlatency` [local receive], or `peerlatency` [remote peer] default to `latency=300`); optional RTMP stream key and SRT passphrase |
| `video_profile` | One of the profiles above |
| `tracks` | The audio mix: see [Audio matrix](audio-matrix.md). RTMP takes one track |
| `audio_format` | SRT-only shortcut without a mix: `aac-4x2` sends channels 1–8 as four stereo 192 kbps AAC tracks, `aac-8x2` sends 1–16 as eight |
| `transport_bitrate_kbps` | SRT only: constant rate of the whole MPEG-TS. At least 5% above video plus audio. Off unless you write it, and best left off: [known problem](outputs-srt-rtmp.md#transport) |
| `reconnect` | `initial_backoff_ms` (1000) and `max_backoff_ms` (30000) |

Choose either `tracks` or `audio_format` for a destination. If you omit both, it receives channels 1 and 2.

## Environment

| Variable | Meaning |
|---|---|
| `BME_API_TOKEN` | At least 16 printable ASCII characters (no spaces). Required to open the API beyond the local machine |
| `BME_REQUIRE_GPU=1` | The container refuses to start without a working NVENC |
| `BME_STATE_DIR` | Directory where the engine keeps the [audio mapping](api.md#audio-mapping) and the [stopped destinations](api.md#after-a-restart) and how the last run ended, across restarts. The image uses `/app/state`, which needs a volume to outlive the container, as in the Compose example |
