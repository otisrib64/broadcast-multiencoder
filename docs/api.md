# API

`bme-control` is one address for all programs. It keeps no state of its own: it asks each engine every 500 ms, and answers a command only after the engine has applied it. If it stops, the programs stay on air.

```bash
export API=http://127.0.0.1:8080/api/v1
export AUTH="Authorization: Bearer $BME_API_TOKEN"

curl -H "$AUTH" $API/programs
```

## Commands

Every command answers with the new state of the program.

| Method and path | Body | Effect |
|---|---|---|
| `GET /programs`, `GET /programs/{id}` | | State |
| `POST /programs/{id}/start`, `/stop` | | All destinations on or off air. Input and encoder keep running. A stop [survives a restart](#after-a-restart) |
| `POST /programs/{id}/contingency` | `{"mode": "force_slate"}` | `force_slate`, `force_live`, or `auto` |
| `PATCH /programs/{id}/delays` | `{"video_ms": 0, "audio_ms": 40}` | A missing field becomes 0 |
| `PATCH /programs/{id}/output-buffer` | `{"enabled": true, "ms": 50}` | Turns the [output buffer](#output-buffer) on or off. Without `ms` it is 50 |
| `POST /programs/{id}/destinations/{dest}/{action}` | | `start`, `stop`, or `reconnect` one destination. `reconnect` does nothing to one that is stopped |
| `PATCH /programs/{id}/audio/matrix` | see below | Changes one gain on air |
| `GET /programs/{id}/audio/mapping` | | The mapping on air ([below](#audio-mapping)) |
| `PUT /programs/{id}/audio/mapping` | see below | Replaces whole mappings at once |
| `DELETE /programs/{id}/audio/mapping` | | Goes back to the program file |

Bring the commentary (channel 5) down 6 dB on the left side of one destination, over 200 ms:

```bash
curl -X PATCH -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/matrix \
  -d '{"destination_id": "rtmp-primary", "input_channel": 5, "output_channel": 1,
       "gain_db": -6, "muted": false, "ramp_ms": 200}'
```

`output_channel` is 1 for left and 2 for right. `track` chooses the track, from 0.

| Status | Meaning |
|---|---|
| 401 | Missing or wrong token |
| 403 | No token is configured and the request came from a web page or by another host name |
| 404 | No such program or destination |
| 422 | The engine refused the command, and says why |
| 502, 503 | The engine does not answer, or is not configured |

## Sound and picture

Each online program exposes `engine.status.audio_peak_dbfs` in `GET /api/v1/programs`. The engine exposes the same array directly in `GET /v1/status`. Index 0 is program channel 1. Each value is the sample peak in dBFS of the latest 48 kHz bus block after contingency muting and before destination gains. Silence has a floor of −120 dBFS. An older engine may provide an empty array. Polling can miss transients. These values are instantaneous telemetry, with no automatic corrective action.

The state of each program has `input_sync`, which says how well the input keeps time:

| Field | Meaning |
|---|---|
| `av_offset_ms` | Distance between sound and picture that the engine adds right now. Positive: the sound is late. The delays you configured are not included |
| `jitter_ms` | How uneven the arrivals of the last second were |
| `level` | `attention` from 20 ms apart (or one frame, if longer) or with arrivals 50 ms uneven, `alert` from twice that distance. It returns to `steady` after 5 calm seconds, and every change is in the log |
| `frames_skipped_total`, `frames_repeated_total` | Single frames skipped or shown twice to follow the clock of the sender |
| `clock_jumps_total` | Corrections too large to spread over time: each one is a visible skip |

When sound stops arriving for one second under a live picture, `ingest_health` becomes `degraded` and names the input tracks, from 0, as in the `audio_map`. The log has an `input_sound` line for each change. Only missing packets count: a track that sends silence is healthy, and `audio_peak_dbfs` shows it.

**It cannot see an error that is already in the signal.** For that, send a flash with a beep and measure the output.

## Output buffer

The state of each program has `output_buffer` ([what it does](configuration.md#output_buffer)):

| Field | Meaning |
|---|---|
| `enabled`, `ms` | The setting in use |
| `holding_ms` | How long pictures wait in the buffer right now, without the configured delay |
| `lowest_margin_ms` | Shortest wait since the buffer was set. Close to 0: make it longer. Negative: something left late |
| `late_units_total` | Frames and sound blocks that left late because the buffer was too short. The log has an `output_late` line, at most one every 10 s |
| `swing_ms` | How uneven the encoder delivered in the last minute: slowest minus fastest unit of the worst stream, before the buffer. **Measured even while it is off**, to show whether you need it |
| `highest_swing_ms` | The highest since the start or since the buffer or the delays were set. Losing the input counts too |

Like the delays, it goes back to the program file after a restart.

## Audio mapping

Any program channel can go to any position of any destination, and one command changes them all. Here channel 8 goes to position 1, and channel 3 to position 2:

```bash
curl -X PUT -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/mapping \
  -d '{"destinations": [{"id": "rtmp-primary", "tracks": [
        {"L": [{"channel": 8, "gain_db": 0}], "R": [{"channel": 3, "gain_db": 0}]}]}]}'
```

- `tracks` has the format of the [program file](audio-matrix.md). Position 1 is `L` of the first track, 2 is its `R`, 3 is `L` of the second track, and so on.
- Each destination in the list gets a **whole new mapping**. Send all of its tracks, with both sides; `[]` is silence. Destinations that are not in the list stay as they are.
- Everything changes in the same instant, with a crossfade of `ramp_ms` (optional, 20 by default). If anything in the command is wrong, nothing changes.
- The number of tracks is fixed by the program file.

`GET` asks the engine and answers with the same `destinations`, ready to edit and send back, plus `storage`. A muted channel is not in the list.

| `storage` | After a restart |
|---|---|
| `saved` | The mapping comes back by itself |
| `saving` | Being written, usually for a few milliseconds |
| `failed` | It would be lost: the directory cannot be written. The log says why |
| `disabled` | It would be lost: the engine has no `BME_STATE_DIR` |

This covers the changes of single gains too. Delays and the slate still go back to the program file.

**If you edit the audio of a destination in the program file, the file wins** and the conflicting destination is ignored with a warning. Invalid or incompatible snapshots survive startup unchanged. Storage reports failed until an explicit edit saves the active mapping.

## After a restart

With `BME_STATE_DIR`, a destination that was stopped through the API stays stopped when the engine restarts, for whatever reason, and the log says `still_stopped`. `start` puts it back on air and is remembered too. **Before an event, check that the destinations are `streaming`.** Without the directory, or if the file cannot be read, every destination goes on air. `--off-air` always starts with everything stopped.

The stop is written to disk right after it takes effect, usually within milliseconds. A power cut in that instant can lose it.

## Live state

`GET /api/v1/events` is a WebSocket. It sends the complete state at connection and coalesces changes over 500 ms. Each connection has a five-second send deadline and a 64 KiB inbound message limit. The service allows 64 concurrent sockets and returns HTTP 429 when full. Snapshots may skip transitions. They provide no replay or delivery acknowledgement. Bearer-protected browser clients need a trusted backend that supplies the header. Keep tokens out of URLs.

## Bitfocus Companion

There is no dedicated module yet. The *Generic HTTP Requests* connection sends the commands above, with the `Authorization` header.

## Prometheus

`GET /metrics`, with the same token. The ones worth an alert:

| Metric | Alert when |
|---|---|
| `bme_engine_up` | 0 |
| `bme_program_ingest_locked` | 0: no healthy input |
| `bme_contingency_freeze_active` | 1 during confirmed freeze |
| `bme_audio_encoder_drops_total` | Audio blocks dropped in pre-AAC queues |
| `bme_contingency_slate_active` | 1: viewers see the slate |
| `bme_destination_state` | the `streaming` state is 0 |
| `bme_ingest_frames_dropped_total`, `bme_ingest_audio_late_total`, `bme_destination_dropped_units_total` | increasing |
| `bme_audio_clipped_samples_total` | increasing: the mix is too loud |
| `bme_output_late_units_total` | increasing: the output buffer is too short |
| `bme_input_sync_level` | 2: sound and picture are drifting apart |

`bme_ingest_frames_dropped_total` counts frames that arrived too late or did not fit the queue. It does not count the single frames skipped to follow a sender whose clock runs fast.

## The engine's own API

Each engine also answers on its own port (`127.0.0.1:9100` by default): `GET /v1/status`, `POST /v1/command`, and `GET /healthz`. Beyond the local machine, both services refuse to start without `BME_API_TOKEN`. Only `/healthz` is open.

## Integration and failure contract

Use the v1 paths and tolerate new JSON fields. Read program, ingest, contingency and destination states separately. A healthy HTTP endpoint only proves that the process answered. A missing peak array on an older engine means no measurement. Read `liveness.contingency_freeze_active` alongside `contingency_slate_active`. A false value on a legacy peer cannot establish live video.

```bash
curl --fail-with-body -H "$AUTH" "$API/programs/pgm1"
curl --fail-with-body -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"mode":"force_live"}' "$API/programs/pgm1/contingency"
```

The second command releases manual recovery when pictures are available. In automatic recovery it pins live until an explicit `auto`. Verify the returned mode and subsequent snapshot. For direct engine writes supply `X-BME-Program-Id: pgm1` on POST /v1/command. A mismatch returns 409 before any change. The controller retains its preliminary status check for older engines that ignore this optional header. Upgrade engines first.

| Response | Operator action |
|---|---|
| 401 | Verify bearer configuration |
| 404 | Check program and destination IDs |
| 422 | Inspect the rejected setting |
| 502 / 503 | Check engine address, identity and availability. Read back actual state before retrying |
| 429 on upgrade | Back off and consolidate subscribers |

Use REST to reconcile after timeouts or websocket reconnects. Neither log output nor snapshots guarantee delivery of critical alarms. Design a separate supervisor with durable event IDs, acknowledgement, deduplication and an external heartbeat before depending on GPU-loss notifications. Track affected program and stream IDs, retain the last fault across restart, and never silently switch to CPU. OpenAPI generation and compatibility tests against a previous release are pending.
