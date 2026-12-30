# Troubleshooting

Diagnostic entries for failures proven by the engine, control service, and field tests. For term definitions, see the [glossary](glossary.md). For alarm definitions and debouncing timings, see [Alarms](api.md#alarms) and [Alarm / AlarmBook](glossary.md#project-terms).

## Startup and configuration

### Container refuses to start with `BME_REQUIRE_GPU=1`

- **Symptom:** The engine container exits immediately before loading the program file.
- **What the API or log shows:** JSON error on stderr with `"operation": "preflight"` and one of `"nvidia-smi unavailable with BME_REQUIRE_GPU=1"`, `"NVIDIA GPU inaccessible (check Container Toolkit / cgroupfs #48)"` (NVIDIA Container Toolkit issue #48, a systemd cgroups bug), or `"GStreamer NVENC plugin (nvcudah264enc/nvh264enc) unavailable"`.
- **Cause:** `docker/entrypoint.sh` blocks startup when `BME_REQUIRE_GPU=1` and the GPU or NVENC plugins are missing. With systemd cgroups, `systemctl daemon-reload` can remove GPU access from running containers.
- **What to do:** Run `bench/host_preflight.sh`. Confirm the NVIDIA driver and Container Toolkit are installed. Switch Docker to `native.cgroupdriver=cgroupfs` as described in [preparing a Linux server](hardware.md#preparing-a-linux-server). Preflight does not check free NVENC sessions; verify session capacity separately.

### Unknown field or typo in program file

- **Symptom:** `bme-engine validate` or `run` exits with failure before going on air.
- **What the API or log shows:** `"operation": "bme_engine"` with a YAML/JSON parse error reporting an unknown field.
- **Cause:** All config structs use `deny_unknown_fields`, so typos fail closed instead of silently going on air.
- **What to do:** Check field names and nesting against [Configuration](configuration.md) and run `bme-engine validate program.yaml`.

### Wrong or missing `config_version`

- **Symptom:** `bme-engine validate` or `run` exits immediately before initializing GStreamer.
- **What the API or log shows:** `"operation": "bme_engine"` with `unsupported config_version <n>: expected 1`, or a YAML/JSON parse error reporting missing field `config_version`.
- **Cause:** Every program file requires `config_version: 1` (`crates/core/src/config.rs`).
- **What to do:** Set `config_version: 1` at the top level of the program file and re-run `bme-engine validate program.yaml`.

### 1080i `preserve` refused on NVENC or OpenH264

- **Symptom:** Validation or startup fails on an interlaced program file.
- **What the API or log shows:** `"operation": "bme_engine"` with ``Nvenc cannot encode interlaced video: use `deinterlace` `` or ``Openh264 cannot encode interlaced video: use `deinterlace` `` on `video_profiles.<name>.interlaced`.
- **Cause:** Turing through RTX 40 GPUs have no native field-based encoding, and OpenH264 cannot encode interlaced fields. Passing 1080i through NVENC without deinterlacing produces combing on moving edges.
- **What to do:** Set `interlaced: deinterlace` and set `fps` to the field rate (for `1080i5994`, use `fps: 60000/1001`). Only `x264` (QA image) accepts `interlaced: preserve`, and it requires `fps: 30000/1001` for `1080i5994`. See [1080i](hardware.md#1080i).

### AV1 over SRT, HDR, 4:2:2/4:4:4, or CQP refused

- **Symptom:** `bme-engine validate` or `run` rejects a syntactically valid config.
- **What the API or log shows:** `"operation": "bme_engine"` with one of:
  - `AV1 over SRT is not implemented by this engine version`
  - `HDR is not implemented by this engine version`
  - `4:2:2/4:4:4 encoding is not implemented by this engine version`
  - `H.265 or AV1 on a CPU encoder is not implemented by this engine version`
  - `use cbr, or vbr on nvenc: cqp would ignore bitrate_kbps`
- **Cause:** The schema parses reserved values (`bt2100-hlg`, `bt2100-pq`, `yuv422`, `yuv444`, `cqp`, `ndi`, `st2110`), but `ensure_supported` refuses unimplemented modes and `cqp`.
- **What to do:** Use `bt709-limited`, `chroma: yuv420`, `rate_control: cbr` (or `vbr` on NVENC, though `vbr` is uncapped), `nvenc` for H.265/AV1, and `protocol: ertmp` for AV1. See [Which codec goes where](outputs-srt-rtmp.md#which-codec-goes-where).

### Missing environment variable, weak SRT passphrase, or invalid URI

- **Symptom:** Startup fails immediately when resolving endpoints.
- **What the API or log shows:** `"operation": "bme_engine"` with `environment variable is not set`, `SRT passphrase must have 10 to 79 characters`, `must start with srt://`, `parameter '...' is missing '='`, or `must start with rtmp:// or rtmps://`.
- **Cause:** A `*_env` variable is missing or empty, a literal secret was typed instead of an uppercase variable name, or an SRT passphrase is outside 10–79 bytes (UTF-8 byte length; the error message says `"characters"`). SRT URIs also fail on a bare query key without `=`, a `#` fragment, quotes, or whitespace.
- **What to do:** Set the named environment variable (10–79 bytes for SRT passphrases). Use `key=value` for every SRT query parameter (e.g., `?mode=caller&latency=300`). Never put secrets in YAML.

### Encoder `bframes`, `lookahead`, `preset`, or `tune` rejected

- **Symptom:** Startup fails on video profile settings, or a GPU exits when initializing the encoder.
- **What the API or log shows:** `this encoder takes at most N` (for `bframes` or `lookahead`), `expected p1 to p7`, `expected hq, ll, or ull`, or `<element>: '<value>' is invalid for <property>`.
- **Cause:** Encoder limits are: `nvenc` allows up to 7 B-frames and 32 lookahead frames; `x264` allows 16 and 250; `openh264` allows 0 for both. Some NVIDIA cards accept fewer B-frames for H.265 than the general limit, so the engine fails during element setup.
- **What to do:** Lower `bframes` or `lookahead` to fit the encoder and GPU card. Keep `preset` and `tune` populated on CPU encoders (any string is accepted because CPU encoders skip the `p1`–`p7` / `hq`–`ll`–`ull` value checks).

### Startup refuses non-loopback bind without token

- **Symptom:** `bme-engine` or `bme-control` exits immediately when bound to `0.0.0.0` or a LAN IP.
- **What the API or log shows:** `refusing to bind <addr> without BME_API_TOKEN: control routes would be unauthenticated`, or `BME_API_TOKEN must have at least 16 printable ASCII characters`.
- **Cause:** Binding beyond loopback requires `BME_API_TOKEN` with at least 16 printable ASCII non-space characters.
- **What to do:** Export a compliant `BME_API_TOKEN` (16+ printable ASCII characters, no spaces), or bind to `127.0.0.1` for local-only access.

## Input and ingest

### Input never connects (slate or freeze stays on air)

- **Symptom:** Outputs carry only the slate (or black when no slate PNG is set).
- **What the API or log shows:** `input_last_frame_age_ms` stays `null`, `ingest_health` is `lost`, and alarms `input_lost` (critical) and `not_live` are active. `input_srt` is absent.
- **Cause:** Firewall blocks the UDP port, both ends use `caller` (or both `listener`), Docker lacks `/udp`, or SRT passphrases do not match. SRT rejects mismatched passphrases without explaining why.
- **What to do:** Set one side to `listener` and the other to `caller`. Open and publish the UDP port (`/udp` in Compose). Confirm identical 10–79 UTF-8 byte passphrases (error text says `"characters"`). Check latency units: milliseconds in `latency_ms`, this engine's `srt://` URIs, and vMix; microseconds in OBS and FFmpeg. See [Three traps](connecting.md#three-traps).

### SRT input disconnects every 2 s, 5 s, or 8 s

- **Symptom:** `ingest_sessions_total` keeps climbing and live video never stays up.
- **What the API or log shows:** `"operation": "ingest_session_ended"` with one of:
  - `"client connected but sent nothing for 5000 ms"` — a peer connected and sent no bytes.
  - `"sender silent for 2000 ms"` — a connected sender stopped sending data.
  - `"connected but no decodable video for 8000 ms"` — bytes arrived, but no video frame decoded.
- **Cause:** The engine drops idle or silent callers so a replacement sender can take the listener slot. It also tears down sessions that produce no decodable video (wrong codec, no keyframes, or corrupt transport).
- **What to do:** For 5 s/2 s timeouts, check the sender's network path and restart the sender. For 8 s timeouts, send H.264 or H.265 in MPEG-TS with a 1–2 s keyframe interval. Confirm a decoder exists for 4:2:2 or 10-bit video (RTX 40 decodes 4:2:2 and 10-bit H.264 on CPU).

### `input_degraded` from scan-type mismatch or unsupported PID

- **Symptom:** Video may still play, but `ingest_health` reports `degraded`.
- **What the API or log shows:** Alarm `input_degraded` (warning) with reason `"input is interlaced, configuration expects progressive"`, `"input is progressive, configuration expects interlaced"`, or `"unsupported stream <kind> on PID 0x<hex> ignored"`.
- **Cause:** Incoming stream scan type does not match the program file, or the MPEG-TS PMT declares a codec the engine ignores (for example AC-3, E-AC-3, or Opus). Ignored PIDs matching known audio stream types or descriptors (`psi.rs`) still occupy their track index so later languages do not shift.
- **What to do:** Match `input.video.format` (and `video_profiles.<name>.interlaced`) to the actual incoming signal. Configure the sender to output AAC (ADTS or LATM/LOAS) or MPEG-1/2 audio at 48 kHz.

### Missing DeckLink plugin, hardware, or device permissions

- **Symptom:** Experimental DeckLink program fails at startup or loops on ingest session errors.
- **What the API or log shows:** Startup failure `"missing GStreamer elements: decklinkvideosrc, decklinkaudiosrc"` if the plugin is absent; otherwise `"operation": "ingest_session_ended"` with `"ingest pipeline rejected PLAYING"` or a GStreamer bus error when opening the device.
- **Cause:** The GStreamer DeckLink plugin is not installed, Blackmagic Desktop Video drivers or `/dev/blackmagic/io*` device nodes are missing/not mounted, the user lacks device permissions, or another process holds the sub-device.
- **What to do:** Check `/dev/blackmagic/io*` with `bench/host_preflight.sh`, install compatible Desktop Video drivers and the GStreamer DeckLink plugin, mount device nodes with read/write permissions into the container if containerized, and confirm no other program claims the same `device_number`. See [Embedded SDI](audio-matrix.md#embedded-sdi).

### DeckLink input stays degraded or shows no signal

- **Symptom:** Experimental DeckLink capture stays on slate/freeze or drops incoming frames.
- **What the API or log shows:** Alarm `input_degraded` (warning) with reason `"expected <format>, received <caps>"`. When signal drops without a caps change, `ingest_health` becomes `lost` and `input_lost` fires.
- **Cause:** The configured `input.video.format` does not match the SDI signal detected by `decklinkvideosrc`. DeckLink capture drops frames while incompatible and resets recovery on signal loss. It bypasses SRT inactivity timeouts (`2 s` / `5 s` / `8 s`), so a stalled driver without a bus error will not auto-reopen.
- **What to do:** Check the Blackmagic driver, Desktop Video duplex profile, and `device_number`. Match `input.video.format` to the physical SDI raster, scan type, and frame rate. Check cable lock and restart the engine if capture stalls without a bus error.

### 1080i combing on movement

- **Symptom:** Moving edges show horizontal sawtooth lines on output.
- **What the API or log shows:** No engine error is raised if the source itself was already woven upstream, or if a sender mislabels interlaced video as progressive.
- **Cause:** Two fields were woven into one progressive frame instead of deinterlaced, or field order (`tff` vs `bff`) is swapped.
- **What to do:** Confirm `input.video.format` is `1080i5994` (or `1080i50`), verify `input.video.field_order` (`tff` default, or `bff`), and keep `interlaced: deinterlace` on NVENC. Verify the upstream sender is not already weaving fields.

## Audio and sync

### Sound lands on the wrong channel

- **Symptom:** Commentary or ambience plays on the wrong track or stereo side.
- **What the API or log shows:** No alarm; audio arrives healthy with `audio_peak_dbfs` showing signal on the shifted channels.
- **Cause:** The engine assigns `input.audio_map` `track` numbers (0, 1, 2, …) by **ascending MPEG-TS audio PID**, including declared audio PIDs the engine cannot decode. If a sender adds a track with a lower PID mid-session, later tracks renumber on air.
- **What to do:** Inspect the sender's PMT with `ffprobe` and map `track` numbers in ascending PID order. Configure the sender to announce all audio tracks from session start.

### Missing audio track degrades ingest (`input_sound`)

- **Symptom:** One mapped language or stem goes silent while picture remains live.
- **What the API or log shows:** `"operation": "input_sound"` with `"missing_tracks": [...]`, `ingest_health` becomes `degraded` (`"no sound arrives on input tracks [...]"`), and alarm `input_degraded` (warning) fires.
- **Cause:** A mapped track stopped delivering packets for more than 1 s while video is live (coded silence still counts as arriving). Absent tracks are filled with silence automatically so the mixer does not stall other tracks.
- **What to do:** Check the missing PID on the sender. Remember that a track sending digital silence does *not* trigger `input_sound`; watch `audio_peak_dbfs` (in the JSON API, not Prometheus) to detect silent feeds.

### A/V drift or uneven arrivals (`input_sync`)

- **Symptom:** Sound and picture drift apart or arrivals become bursty.
- **What the API or log shows:** `"operation": "input_sync"`, alarm `input_sync` (`warning` at `attention`, `critical` at `alert`), and `input_sync.av_offset_ms`, `jitter_ms`, `clock_jumps_total`, `frames_skipped_total`, `frames_repeated_total`. Prometheus `bme_input_av_offset_ms` drops the sign (absolute value only). Use the JSON API to tell late audio (positive) from early audio (negative).
- **Cause:** `attention` fires when `|av_offset_ms| >= max(20 ms, 1 frame)` or `jitter_ms >= 50 ms`. `alert` fires at twice the offset threshold (never on jitter alone). It clears after **8 s total** (5 s calm in `SyncAlarm` plus 3 s clear hold in `AlarmBook`), and resets immediately when leaving live video. Large `jitter_ms` or `clock_jumps_total` signals an unsteady sender (like FFmpeg reading a file) or a stall exceeding `input.reserve_ms`.
- **What to do:** Use a steady hardware clock for on-air feeds. Raise `input.reserve_ms` (default 150 ms, up to 1000 ms) for unsteady senders. Stray future timestamps log `"operation": "stray_timestamp"` and are stripped by `StampGuard`. `input_sync` measures only offset added by the engine; use a flash/beep test to check source sync.

### Clipped audio samples (`audio_clipped_samples_total`)

- **Symptom:** Distortion or harsh clipping on loud peaks in a destination mix.
- **What the API or log shows:** `liveness.audio_clipped_samples_total` (Prometheus `bme_audio_clipped_samples_total`) increments above 0.
- **Cause:** The mixer sums in 32-bit float with no limiter, compressor, or automatic gain control, then clamps output samples above `±1.0` (0 dBFS) and replaces `NaN` samples before AAC encoding. Two channels summed at 0 dB can exceed full scale.
- **What to do:** Lower the gains in the destination's `tracks` (or live via `PATCH /api/v1/programs/{id}/audio/matrix`) so combined peaks stay below 0 dBFS. Check `audio_peak_dbfs` for hot input channels.

### Audio blocks dropped before AAC encoding (`bme_audio_encoder_drops_total`)

- **Symptom:** Audible gaps or dropouts on one or more output audio tracks under load.
- **What the API or log shows:** `liveness.audio_encoder_drops_total` (Prometheus `bme_audio_encoder_drops_total`) increments above 0.
- **Cause:** Each destination track's `avenc_aac` input queue (`appsrc` with downstream leaky drop and `max-time` of 5 s) overflowed because AAC encoding could not keep up with the 48 kHz audio bus.
- **What to do:** Check host CPU headroom, total AAC encoder count ([capacity model](architecture.md#capacity-model)), and process load. On a GPU host, confirm video is encoding on NVENC rather than falling back to CPU.

## Outputs and network

### Destination fails to connect or stalls

- **Symptom:** A destination cycles through `connecting` and `reconnecting`, while other destinations keep streaming unaffected.
- **What the API or log shows:** Alarm `destination_down` (warning when `failures_total == 0`, critical once a failure occurs), `"operation": "destination_state"`, and `last_error_redacted` containing one of:
  - `"connect timeout"` (10 s timeout for callers; 60 s if waiting for media — for example, while a delay line fills up or before the first keyframe, when at least one source queue is empty while the gate is open, or all queues are empty while closed)
  - `"peer stopped accepting data"` (connected, but zero bytes accepted for 5 s)
  - `"Unacceptable TLS certificate"` (on `rtmps://`)
  - `"'publish' cmd failed"` (RTMP server refused the stream)
  - `"receiver disconnected"` (SRT listener lost its peer)
- **Cause:** Network/firewall block, wrong URL, expired or invalid RTMP stream key, intercepted or invalid TLS certificate, or a stalled receiver. Backoff resets after 20 s of healthy streaming (SRT listeners retry every 200 ms for the first 3 attempts, then every 1 s).
- **What to do:** Confirm reachability and firewall rules. For `Unacceptable TLS certificate`, check the `rtmps://` hostname and whether a proxy intercepts TLS. For `'publish' cmd failed`, verify `key_env` and that the ingest slot is active (see [YouTube setup](connecting.md#youtube-facebook-twitch-and-others)).

### Output pacing jitter or late units (`output_late`)

- **Symptom:** With `output_buffer` enabled, frames leave late and output pacing varies.
- **What the API or log shows:** `"operation": "output_late"` (at most once every 10 s), `output_buffer.late_units_total` (Prometheus `bme_output_late_units_total`) increments, and `output_buffer.lowest_margin_ms` approaches 0 or goes negative.
- **Cause:** Encoding time plus sender stalls exceeded `output_buffer.ms` (after the 5 s warm-up window, during which measurements are skipped). `holding_ms` monitors the primary video stream (first video profile) only.
- **What to do:** Check `output_buffer.swing_ms` and `highest_swing_ms` to see the encoder spread. Increase `output_buffer.ms` (range 20–2000 ms) via `PATCH /api/v1/programs/{id}/output-buffer`, or check GPU/CPU load if encoder stalls are growing. Remember that `output_buffer` does not compensate for network jitter after the encoder—use SRT `latency` for that.

### Slow destination drops whole GOP tails (`dropped_units_total`)

- **Symptom:** Receiver sees skipped video seconds while other destinations stay clean.
- **What the API or log shows:** `dropped_units_total` (Prometheus `bme_destination_dropped_units_total`) rises on the affected destination.
- **Cause:**
  - The destination gate starts closed (`AwaitingKeyframe`), dropping pre-keyframe audio until the first keyframe opens it. Once open, it closes when queued video reaches 2 s or queued bytes reach 64 MiB, dropping whole GOP tails (never mid-GOP holes). It reopens on a keyframe once drained to 500 ms or below and under 64 MiB.
  - Other increments of `dropped_units_total`: units arriving after the first keyframe of a rebased RTMP session whose shifted `pts`/`dts` would be negative, or units refused by Enhanced FLV (`"operation": "unit_refused"`).
- **What to do:** Check bandwidth and receiver throughput on that single destination. Confirm `gop_frames` is reasonable (for example 120 at 59.94 fps = 2 s) so recovery waits are short.

### SRT packet drops and picture glitches

- **Symptom:** Periodic macroblocking (blocky squares in compressed video) or brief audio cutouts over SRT without disconnecting.
- **What the API or log shows:** `packets_dropped` (Prometheus `bme_input_srt_packets_dropped` or `bme_destination_srt_packets_dropped`) rises. `packets_lost` (Prometheus `bme_input_srt_packets_lost` or `bme_destination_srt_packets_lost`) and `packets_retransmitted` (JSON API only, not Prometheus) alone are normal over the internet when recovered in time.
- **Cause:** The SRT latency window is too short for the RTT and loss rate (below 4× RTT), or Linux kernel UDP socket buffers are too small.
- **What to do:** Set SRT `latency` to at least 4× `rtt_ms` (double it above 5% loss; see [Choosing the SRT window](outputs-srt-rtmp.md#choosing-the-srt-window)). Raise kernel UDP buffers on the host:
  ```bash
  sudo sysctl -w net.core.rmem_max=104857600 net.core.wmem_max=104857600
  ```
  Run `bench/host_preflight.sh` to verify both `rmem_max` and `wmem_max` are at least 104,857,600 bytes (100 MiB).

### Receiver drops frames or loses sync with `transport_bitrate_kbps`

- **Symptom:** Hardware MPEG-TS receiver drops frames or drifts out of sync when a still scene becomes busy.
- **What the API or log shows:** `"operation": "unsafe_fixed_muxrate"` warning logged at startup with `"risk": "PCR may lead decode timestamps"`.
- **Cause:** With `transport_bitrate_kbps` set, `mpegtsmux` emits null-padded constant-muxrate bursts per frame. When a calm scene jumps to a busy one, filler packets carry the stream clock ahead of the next coded frame's decode timestamp, so PCR can run up to about 1 s ahead.
- **What to do:** Remove `transport_bitrate_kbps` from the destination unless the receiver strictly requires constant-rate MPEG-TS. See [Transport](outputs-srt-rtmp.md#transport).

## State and recovery

### `state_not_saved` alarm active

- **Symptom:** Alarm reports that restarts would lose stopped destinations or live audio mappings.
- **What the API or log shows:** Alarm `state_not_saved` (`critical` when `recovery.stops` is `failed`; `warning` otherwise) with reason `"a restart would lose the audio mapping"`, `"a restart would lose the stopped destinations"`, or `"the disk is slow to save the ..."`. Logs may show `"stopped_destinations_not_saved"` or `"audio_mapping_not_saved"`.
- **Cause:** `BME_STATE_DIR` is unset/empty (`MappingStorage::Disabled`), the directory is missing or read-only, the disk is full, or disk writes are slow (`Saving` for over 1 s).
- **What to do:** Set `BME_STATE_DIR` to a persistent writable volume (for example `/app/state` in Compose). Verify directory ownership (UID `10001` in the container image) and free disk space.

### All destinations stay stopped after restart (`stopped_destinations_unreadable`)

- **Symptom:** After a restart with `on_restart: resume`, every destination stays `stopped`.
- **What the API or log shows:** `"operation": "stopped_destinations_unreadable"` in logs, `recovery.stops` is `failed`, and alarm `state_not_saved` (critical) is active.
- **Cause:** `<program_id>.stopped.json` exists but is corrupt or has an unknown version. To avoid putting an operator-stopped destination back on air silently, `StopStore` holds **all** destinations stopped and leaves the damaged file untouched as evidence until the operator decides.
- **What to do:** Inspect the damaged file in `BME_STATE_DIR` if you need to know which destinations were stopped. Then explicitly start the desired destinations via the API (or `POST /api/v1/programs/{id}/start`); the next command rewrites the state file cleanly.

### Corrupt or unreadable `<program_id>.audio-mapping.json`

- **Symptom:** After a restart, saved live audio mappings do not return, and `state_not_saved` may fire.
- **What the API or log shows:** `"operation": "audio_mapping_ignored"` naming the file path. If JSON is unreadable or has an unknown version, `audio_mapping.storage` is `failed` and `state_not_saved` (warning) fires. If one destination is missing, changed in config, or invalid, only that destination logs `audio_mapping_ignored` while other valid destinations restore.
- **Cause:** Corrupt/truncated file or unsupported `version` field (the engine leaves the damaged file untouched at startup until an operator explicitly saves a new mapping), or an edit to the program file or destination list.
- **What to do:** Inspect the damaged file in `BME_STATE_DIR` if you need old mappings, then move or remove it so new changes save cleanly. You can also re-apply overrides via `PUT /api/v1/programs/{id}/audio/mapping`.

### Program file edit overrides saved live audio mapping

- **Symptom:** After editing a program YAML and restarting, live API audio mapping changes for one destination reverted to the YAML.
- **What the API or log shows:** `"operation": "audio_mapping_ignored"` naming the destination with `"its audio changed in the configuration, which wins"`.
- **Cause:** `MappingStore` records the configured tracks alongside live overrides. When the config file's audio tracks change for a destination, the edited config takes precedence over the saved override.
- **What to do:** Re-apply any desired live changes via `PUT /api/v1/programs/{id}/audio/mapping`, or put them directly into the program YAML.

### Engine exits due to encoder stall or full fan-out queue

- **Symptom:** The engine container exits and restarts (if a restart policy is set). On the next start, `engine_started` logs at `WARN` level with `previous_run` set to `failed` or `interrupted`.
- **What the API or log shows:** `"operation": "bme_engine"` with:
  - `"encoder <key> stopped producing packets"` — no packet for 5 s after running (15 s startup grace).
  - `"encoded distribution queue exhausted or closed"` — 16,384-unit fan-out channel filled.
  - `"program pipeline: <error>"` — fatal GStreamer pipeline error.
  After a failure, the 2 s watchdog starts before `engine.stop(5 s)` finishes, so `release_stuck` fires at 2 s even while workers drain (waiting up to 5 s total for in-flight state writes before `_exit(1)`). On normal shutdown, the 7 s `release_stuck` watchdog waits for teardown (up to 9 s total for state writes); if workers hang past the 5 s stop wait, the main thread calls `_exit(1)` directly without logging `release_stuck`.
- **Cause:** A wedged video/AAC encoder, saturated fan-out thread, or fatal GStreamer pipeline error. The supervisor exits intentionally so the host service manager or Docker can restart the process cleanly.
- **What to do:** Check GPU load, encoder density ([sizing](hardware.md#sizing)), driver health, and CPU headroom. Inspect `recovery.previous_run` in the API after restart.

### Engine starts with destinations off air (`waiting_for_operator` / `still_stopped`)

- **Symptom:** Engine is running and healthy, but some or all destinations stay `stopped`.
- **What the API or log shows:** `"operation": "waiting_for_operator"` (all destinations off air) or `"operation": "still_stopped"` listing specific destinations.
- **Cause:** Either `on_restart: stay_off_air` (or `--off-air`) is set, or those destinations were stopped before restart and restored from `<program_id>.stopped.json`.
- **What to do:** Send `POST /api/v1/programs/{id}/start` or `POST /api/v1/programs/{id}/destinations/{dest}/start` to put them on air.

## API and control

### HTTP 401 or 403

- **Symptom:** API requests are rejected with JSON `{"error": "..."}`.
- **What the API or log shows:**
  - `401`: `"missing or invalid bearer token"`
  - `403`: `"without BME_API_TOKEN, only local clients are accepted"`
- **Cause:** Missing/wrong `Authorization: Bearer <token>` header (401), or `BME_API_TOKEN` is unset and the request carries a non-loopback `Host` or browser `Origin` header (403, CSRF/DNS-rebinding protection).
- **What to do:** Send `Authorization: Bearer $BME_API_TOKEN` when configured. Without a token, connect via `127.0.0.1`, `localhost`, or `[::1]` without a cross-site `Origin`.

### HTTP 409 `program mismatch`

- **Symptom:** Direct command to `bme-engine` `POST /v1/command` is rejected.
- **What the API or log shows:** `409` with `{"error": "program mismatch"}`.
- **Cause:** The `X-BME-Program-Id` header does not match the engine's configured `program.id`. `bme-control` sends this header automatically to prevent a miswired URL from steering the wrong program.
- **What to do:** Verify the `--engine <program_id>=<url>` wiring in `bme-control`, or match `X-BME-Program-Id` to the target program's ID.

### HTTP 429 on WebSocket or SSE stream

- **Symptom:** New connections to `/api/v1/events` (WebSocket) or `/api/v1/events/stream` (SSE) fail immediately.
- **What the API or log shows:** HTTP `429 Too Many Requests`.
- **Cause:** `bme-control` caps both WebSocket state readers and SSE event readers at 64 concurrent connections each. Slow readers that stop accepting messages for 5 s are disconnected automatically.
- **What to do:** Close unused clients, back off before reconnecting, and fan out snapshots from a shared client when serving many dashboards.

### HTTP 502 / 503 and `engine_unreachable` alarm

- **Symptom:** Control plane shows a program offline or commands fail.
- **What the API or log shows:** Alarm `engine_unreachable` (raised by `bme-control`, never by the engine), `bme_engine_up == 0` in Prometheus, HTTP `502` (`engine unreachable: ...`), or HTTP `503` (`has no engine address configured` from `bme-control`, or `"the engine is ending: the command was not applied"` from the engine during shutdown). Live Prometheus series disappear while unreachable so dashboards never graph stale values.
- **Cause:** Engine is stopped, restarting, shutting down, timed out (1 s status poll; up to 4 s for commands because `status()` runs first for 1 s before the 3 s `POST /v1/command`; up to 2 s for `config`/`info`), or answered with a different `program_id`.
- **What to do:** Check engine status, logs, and `/healthz` (open without a token). Verify `--engine` uses plain `http://host:port` matching the engine's `program_id`. Read back state before retrying mutating commands.

### Missing log lines (`log_lines_dropped`)

- **Symptom:** Log stream gaps during heavy bursts or stalled log collection.
- **What the API or log shows:** `"operation": "log_lines_dropped"` with `"lines": <count>` written to stderr only (not stored in event history).
- **Cause:** The non-blocking stderr log queue holds 1,024 lines. If the log reader stalls (full disk under container logs, paused terminal), excess lines are dropped so media processing never blocks.
- **What to do:** Check disk space and log-collector throughput. Query `GET /api/v1/events/history` on `bme-control` for recent events kept in memory.
