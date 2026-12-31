# Troubleshooting

Start with `GET /api/v1/programs/{id}` on the control service. Check `engine.link` first. If it is `online`, the readings below are under `engine.status`. Compare two readings to see which counters are rising. See [alarms](api.md#alarms) and the [glossary](glossary.md).

## Startup and configuration

### The container exits at preflight

With `BME_REQUIRE_GPU=1`, look for `preflight` in the container log. The [startup check](../docker/entrypoint.sh) needs a working `nvidia-smi -L` and a GStreamer H.264 encoder named `nvcudah264enc` or `nvh264enc`.

Run `bench/host_preflight.sh` on the host. Check that the container can see the card and load the plugin. A passing check does not tell you how many encoding sessions are free. See [host setup](hardware.md#preparing-a-linux-server).

### The program file fails validation

Run `bme-engine validate program.yaml` and read the first error. Fix it and run again. Check spelling, indentation and the top-level `config_version: 1`. The engine checks even unused video profiles. Validation does not open devices, read endpoint variables or try a connection.

| Setting | What to check |
|---|---|
| Interlaced input such as `1080i5994` | Use `interlaced: deinterlace` for NVENC or OpenH264. For one picture per field use `fps: 60000/1001`. Preserving the fields requires x264, the original picture size and `fps: 30000/1001` for this input. |
| Input and color | Choose SRT or DeckLink. Use `bt709-limited` and output `chroma: yuv420`. The engine rejects HDR settings. |
| Codec and protocol | H.265 and AV1 encoding require NVENC. Choose `ertmp` for AV1. See [supported combinations](outputs-srt-rtmp.md#which-codec-goes-where). |
| Rate control | Use `cbr` or, on NVENC, `vbr`. The engine refuses `cqp`. |
| Preset and tune | Both fields are required. NVENC accepts `p1` through `p7` and `hq`, `ll` or `ull`. CPU encoders ignore their values. |
| B-frames and lookahead | The maximums are 7 and 32 for NVENC, 16 and 250 for x264, and zero for both on OpenH264. If a particular encoder rejects a value at startup, try a lower one. |

See the [configuration reference](configuration.md), [file checks](../crates/core/src/config/validation.rs) and [engine restrictions](../crates/engine/src/settings.rs).

### Validation passes but startup fails

- **Environment variable is not set.** Check the environment inside the running service or container. A required variable with an empty value also fails. Put variable names in `*_env` fields and keep secret values out of YAML.
- **Passphrase length.** The message says “characters” but the engine counts 10 to 79 UTF-8 bytes. Use the same secret at both ends.
- **Invalid address.** Use `srt://`, `rtmp://` or `rtmps://` as appropriate. Remove spaces and quotes. SRT rejects `#` fragments and requires a value separator in each option, as in `?mode=caller&latency=300`.
- **Refusing to bind.** For a local API, bind to `127.0.0.1`. For a network address, set `BME_API_TOKEN` to at least 16 visible ASCII characters without spaces. Use the same token for control and its engines.

## Input and ingest

### The program stays on a still picture or black

If `liveness.input_last_frame_age_ms` is `null`, the engine has yet to accept its first picture. If the age keeps growing, it was receiving pictures and stopped. Check `ingest_health` and the latest `ingest_session_ended` event.

For SRT, make one end the caller and the other the listener. Check the UDP port on the firewall and publish it as UDP in Compose. Compare passphrases and the units used for latency. This engine uses milliseconds. See [connection checks](connecting.md#three-traps).

### SRT keeps reconnecting

Watch `liveness.ingest_sessions_total`. The [input supervisor](../crates/engine/src/input/ingest.rs) ends a session in these cases.

| Log text | Next check |
|---|---|
| `client connected but sent nothing for 5000 ms` | A client connected without sending data. Check that the sender has started playback. |
| `sender silent for 2000 ms` | Bytes stopped arriving. Check the sender and the network path. |
| `connected but no decodable video for 8000 ms` | Bytes arrived but no recent picture was accepted. Check for H.264 or H.265 video in MPEG-TS, regular keyframes and a decoder for the source format. |

### Picture plays but the input is degraded

Read the reason in `input_degraded`. If the scan type is wrong, compare the sender's progressive or interlaced format with `input.video.format`. The check runs after any deinterlacing. A mismatch warning can remain for the rest of the session.

For `unsupported stream`, use the packet ID (PID) in the warning to identify the stream. Check the [SRT decoder choices](../crates/engine/src/input/ingest/srt.rs). For sound, try AAC. An ignored audio stream can still take a track number.

### DeckLink fails to open or reports a format error

- For missing `decklinkvideosrc` or `decklinkaudiosrc`, check the GStreamer plugin. For an opening error, check Desktop Video, access to `/dev/blackmagic/io*` and whether another program uses the selected device.
- For `expected …, received …`, compare the SDI size, scan type and frame rate with the program file. The [capture code](../crates/engine/src/input/ingest/decklink.rs) drops incompatible pictures. A previous format error can mask a later signal loss until the card reports a matching format.
- Check the cable and card signal indicator. The SRT timers above do not apply to DeckLink. A driver that stops delivering pictures without reporting an error may need a planned restart. See [DeckLink qualification](hardware.md#decklink-qualification).

### Moving edges look like comb teeth

Check whether the sender has combined two fields taken at different moments and labeled the result progressive. Verify the field order at the source and in the program file (`tff` or `bff`). For interlaced input on NVENC use `interlaced: deinterlace`. See [1080i](hardware.md#1080i).

## Audio and sync

### Sound is on the wrong channel or missing

For SRT, inspect the sender's audio streams with `ffprobe -show_streams recording.ts`. Sort audio PIDs from lowest to highest. The first is track 0, including when the [program map](../crates/engine/src/input/psi.rs) identifies audio the engine cannot decode. Adding a lower PID can shift later tracks. Keep the list stable.

Check `input.audio_map`. Track and channel start at zero. The program channel (`to`) starts at one. Then check the [destination mix](api.md#audio-mapping).

While pictures arrive, a mapped track missing for over a second can raise `input_degraded`. Look for `missing_tracks` in the `input_sound` event. Encoded silence counts as arriving audio. Check `audio_peak_dbfs` in JSON for actual levels. The first value belongs to program channel 1.

### Sound and picture drift apart

Read `input_sync.av_offset_ms` in JSON. Positive means sound is late. Prometheus reports only the rounded distance. This reading covers timing added by the engine before configured delays. Use a simultaneous flash and beep to check the full path.

- **Attention** starts at an offset of 20 ms or one program frame, whichever is longer. A spread in packet delays (`jitter_ms`) of 50 ms also qualifies.
- **Alert** starts at twice the offset threshold. Jitter alone cannot raise it.
- During live video the [sync level](../crates/engine/src/program/av_sync.rs) needs five calmer seconds to fall. Leaving live video resets the level. The [alarm](../crates/core/src/alarms.rs) has a separate three-second clearing period.

Check the sender clock, `clock_jumps_total` and `stray_timestamp` events. If input arrives in bursts, review `input.reserve_ms` (150 ms by default, 100 to 1,000 ms allowed). A late picture can still play. The frame drop counter alone cannot tell you how many pictures viewers missed.

### Loud sounds distort

If `liveness.audio_clipped_samples_total` rises, lower the levels in the affected mix. Two inputs at their original levels can exceed full scale when added. The counter also includes invalid samples replaced during mixing. Compare channel peaks and [adjust individual gains](api.md#commands).

### Output sound has gaps under load

Check `liveness.audio_encoder_drops_total` or `bme_audio_encoder_drops_total`. These count blocks discarded ahead of AAC encoding. Each output track has its own encoder queue. Check CPU load and the [number of audio encoders](architecture.md#capacity-model) even on a video GPU host.

## Outputs and network

### One destination keeps reconnecting

Check its `state.last_error_redacted` during a retry. After three seconds connecting or reconnecting, `destination_down` warns if no failure has been counted yet. It becomes critical after a failure. An SRT listener may simply be waiting for its first receiver.

| Message or symptom | What to do |
|---|---|
| `connect timeout` | Check address, firewall and outgoing media. A caller can time out after 10 s without progress. Waiting for media can extend this to 60 s from opening. |
| `peer stopped accepting data` | Check receiver load and bandwidth. The engine saw no sending progress for over 5 s while it had media to send. |
| RTMPS certificate error | Check the hostname, certificate and any intervening proxy. |
| RTMP publishing refused | Check the server path, stream key and whether the service is ready to accept a stream. See [publishing setup](connecting.md#youtube-facebook-twitch-and-others). |
| `receiver disconnected` | Check whether the last SRT receiver left the listener. |

SRT listeners retry after 200 ms for the first three attempts and after 1 s thereafter. See [retry behavior](outputs-srt-rtmp.md).

### The output is uneven or late

With the [output buffer](api.md#output-buffer) enabled, a negative `lowest_margin_ms` means at least one frame arrived too late for its scheduled release. Measurements skip the first five seconds. `holding_ms` follows the first used video profile only.

Check `swing_ms`, sender stalls and CPU or GPU load. A larger `output_buffer.ms` (20 to 2,000 ms) buys more time at the cost of delay. To change it live, send `enabled` and `ms` together. Omitting `ms` resets it to 50. For loss after transmission, check SRT instead.

### One receiver skips pictures

Watch that destination's `dropped_units_total`. A new connection waits for a keyframe. Under load the [destination](../crates/engine/src/output/destination.rs) stops accepting frames at 2 s of queued video or 64 MiB of queued data. It can resume on a keyframe once video drains to 500 ms or less and bytes are below the limit.

Check bandwidth and the interval between keyframes. The count also includes negative timestamps after an RTMP restart and frames refused during packaging. Look for `unit_refused`.

### SRT shows blocks or brief sound gaps

Compare `packets_lost`, `packets_retransmitted` and `packets_dropped` on the affected link. A lost packet can arrive on retry. Rising drops mean packets were given up. Counts restart with the connection.

Start with an SRT window at least four times `rtt_ms`. See [choosing the window](outputs-srt-rtmp.md#choosing-the-srt-window). On Linux, run `bench/host_preflight.sh` to check the host's UDP buffer limits.

### A fixed-rate receiver loses sync on scene changes

Look for `unsafe_fixed_muxrate`. The stream clock can advance beyond a picture's decode time when `transport_bitrate_kbps` is set. Leave it unset unless the receiver needs a fixed transport rate. See [transport](outputs-srt-rtmp.md#transport).

## State and recovery

### Changes may be lost on restart

For `state_not_saved`, check `audio_mapping.storage`. For `stops_not_saved`, check `recovery.stops`. Both alarms can be active and clear independently. Failed stop storage is critical. A failed mix save, disabled storage or a save pending for a second can raise a warning.

An empty or unset `BME_STATE_DIR` disables storage. Otherwise check that the directory exists, survives container replacement and is writable by the service account. Check free space and the log for `audio_mapping_not_saved` or `stopped_destinations_not_saved`.

### Destinations stay stopped

Check `--off-air`, `on_restart: stay_off_air`, and the events `waiting_for_operator` and `still_stopped`. Even with `resume`, a saved operator stop keeps that output off air.

If you see `stopped_destinations_unreadable`, the [stop store](../crates/engine/src/state/stop_store.rs) treats all outputs as stopped. Preserve a copy of `<id>.stopped.json` before issuing commands. Confirm which outputs may go live. Start each approved one with `POST /api/v1/programs/{id}/destinations/{dest}/start` and verify its state and `recovery.stops`.

### A saved mix is missing

Look for `audio_mapping_ignored`. The engine attempts to preserve the latest rejected file as `<id>.audio-mapping.json.rejected` before replacing it, including when only some entries restore. Copy that backup elsewhere if you need to retain it. If the copy fails, the log says `audio_mapping_backup_failed` and live edits remain available.

If the file is readable, the [mix store](../crates/engine/src/state/mapping_store.rs) checks destinations separately. A changed configured mix wins over a saved edit. Incompatible entries can disappear on the startup write. Review the current mix before [reapplying changes](api.md#audio-mapping).

### The engine exits or restarts

Check `recovery.previous_run` and the log just before exit. Automatic restart depends on the service manager.

- **Encoder stopped producing packets.** The distributor has 15 s to see a stream's first packet and allows 5 s between later packets. Check the distributor and encoder, CPU load, GPU access and [capacity](hardware.md#sizing).
- **Encoded distribution queue exhausted or closed.** The engine could not queue another encoded frame for distribution. Check for a blocked worker or sustained overload.
- **Program pipeline error.** Read the accompanying media error and check the named component.
- **`release_stuck`.** Cleanup exceeded its deadline. After a failure this can happen after 2 s, even while workers are draining. Check the error in that event.

## API and control

| HTTP status | What to check |
|---|---|
| 401 | Send the configured token as `Authorization: Bearer <token>`. |
| 403 | Without a token, use a local client. Check that any Host and Origin headers refer to this machine's loopback address or `localhost`. |
| 409 | A direct engine command supplied an `X-BME-Program-Id` that differs from `program.id`. Check the target before retrying. |
| 429 | Control allows 64 WebSocket state readers and 64 event stream readers per process. Close unused readers and wait before retrying. |
| 502 | Control got no usable engine reply. Check the engine process, token, URL and program ID. A command can take up to 1 s for the status check plus 3 s for the command. Read state before retrying. |
| 503 | Control has no engine address for this program, or a directly contacted engine is shutting down. Control maps an engine's 503 to 502. |

### Control answers but a program is offline

`/healthz` on control checks only that service. Check the engine's `/v1/status` and the matching `--engine id=http://host:port`. Control reports `engine_unreachable` when it cannot obtain status. Live metrics disappear while that link is down.

### Log lines are missing

If `log_lines_dropped` appears on stderr, check disk space and the log reader. The queue holds 1,024 messages. The warning itself goes only to stderr. Look for recent events in [control history](api.md#events) while they are still in memory.
