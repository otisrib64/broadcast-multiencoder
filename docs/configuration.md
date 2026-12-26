# Configuration

One YAML file describes one program: one input, its audio channels, and where it goes. Complete examples: [`config/examples/`](../config/examples/).

```bash
bme-engine validate program.yaml   # checks the file
bme-engine plan program.yaml       # prints what would run, as JSON
bme-engine run program.yaml        # goes on air
```

Unknown fields are errors, so a typo never goes on air silently. **Secrets never live in this file:** fields ending in `_env` hold the *name* of an environment variable, in capitals.

## `program`

| Field | Meaning |
|---|---|
| `id` | Used by the API and the metrics |
| `name` | Shown to people |

## `input`

| Field | Values | Meaning |
|---|---|---|
| `type` | `srt` | The only input implemented today |
| `mode` | `listener` (default), `caller` | Wait for the sender, or call it |
| `port_env` | variable name | UDP port, for `listener` |
| `url_env` | variable name | `srt://` address, for `caller` |
| `passphrase_env` | variable name | SRT encryption, 10 to 79 characters. Without it, anyone who reaches the port can feed the program |
| `latency_ms` | default 200, up to 10000 | SRT window: [at least 4 round trips](outputs-srt-rtmp.md#choosing-the-srt-window) |
| `reserve_ms` | default 150, 100 to 1000 | How late a frame may arrive and still go on air. All of it is added to the latency. Raise it for an unsteady sender |
| `video.format` | `1080p5994`, `1080i5994`, `720p5994`, `1080i50`… | What the sender delivers |
| `video.field_order` | `tff` (default), `bff` | Interlaced input only |
| `video.color` | `bt709-limited` | HDR values parse, but the engine refuses them. Full-range and BT.601 input is converted |
| `audio_map` | list | `track` (audio PIDs in ascending order, from 0), `channel` (inside the track, from 0), `to` (program channel, from 1) |

## `channels`

Optional names, by channel number: `5: "Commentary PT"`. A program has up to 64 channels.

## `delays`

`video_ms` and `audio_ms`, each from 0 to 10000. They can change on air through the [API](api.md).

## `contingency`

| Field | Values | Meaning |
|---|---|---|
| `slate` | path to a PNG | Black when absent |
| `failover_confirm_ms` | 100 to 60000 | Time without frames before the slate |
| `recovery_confirm_ms` | 100 to 60000 | Time of steady input before going back to live |
| `recovery` | `automatic`, `manual` | `manual` waits for the operator |
| `audio` | `silence` | Sound under the slate |

## `video_profiles`

Each profile is encoded **once**, however many destinations use it.

| Field | Values | Meaning |
|---|---|---|
| `codec` | `h264`, `h265`, `av1` | `h265` and `av1` need `nvenc`. [Which goes where](outputs-srt-rtmp.md#which-codec-goes-where) |
| `encoder` | `nvenc`, `openh264`, `x264` | GPU; CPU; CPU in the test image only (GPL) |
| `resolution` | `1920x1080` | |
| `fps` | `60000/1001` | In **frames**: 1080i59.94 is `30000/1001` |
| `interlaced` | `preserve`, `deinterlace` | 1080i input needs `deinterlace` on `nvenc` and `openh264` ([why](hardware.md#1080i)) |
| `chroma` | `yuv420` | |
| `rate_control` | `cbr`, `vbr`, `cqp` | `x264` accepts only `cbr` |
| `bitrate_kbps` | | Video alone |
| `vbv_buffer_ms` | 100 to 10000 | Default 1000 |
| `gop_frames` | 1 to 600 | Keyframe interval |
| `preset`, `tune` | `p1`–`p7`; `hq`, `ll`, `ull` | Always required, but only NVENC uses them |
| `bframes`, `lookahead` | | `openh264` accepts no B-frames |

## `destinations`

| Field | Meaning |
|---|---|
| `id` | Used by the API and the metrics |
| `protocol` | `srt`, `rtmp`, or `ertmp` (Enhanced RTMP, for AV1) |
| `url_env`, `key_env`, `passphrase_env` | Address, RTMP stream key, and SRT passphrase |
| `video_profile` | One of the profiles above |
| `tracks` | The audio mix: see [Audio matrix](audio-matrix.md). RTMP takes one track |
| `audio_format` | SRT shortcut without a mix: `aac-4x2` sends channels 1–8 as four stereo tracks, `aac-8x2` sends 1–16 as eight |
| `transport_bitrate_kbps` | SRT only: constant rate of the whole MPEG-TS. At least 5% above video plus audio |
| `reconnect` | `initial_backoff_ms` (1000) and `max_backoff_ms` (30000) |

Without `tracks` or `audio_format`, a destination receives channels 1 and 2.

## Environment

| Variable | Meaning |
|---|---|
| `BME_API_TOKEN` | At least 16 characters. Required to open the API beyond the local machine |
| `BME_REQUIRE_GPU=1` | The container refuses to start without a working NVENC |
| `BME_STATE_DIR` | Directory where the engine keeps the [audio mapping](api.md#audio-mapping) across restarts. In a container it needs a volume, as in the Compose example |
