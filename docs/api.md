# API

`bme-control` is one address for all programs. It keeps no state of its own: it asks each engine every 500 ms, and answers a command only after the engine has applied it. If it stops, the programs stay on air.

```bash
export API=http://127.0.0.1:8080/api/v1
export AUTH="Authorization: Bearer $BME_API_TOKEN"

curl -H "$AUTH" $API/programs
```

When `BME_API_TOKEN` is unset on loopback, omit `-H "$AUTH"`.

The encoder needs no screen: everything here works without one, and any dashboard, Bitfocus Companion (button/automation controller widely used in live production), or script is a separate program that uses these addresses. To build one, follow the [dashboard guide](dashboard.md). For broadcast and project terms, see the [glossary](glossary.md). The full description for tools is in OpenAPI format at `GET /api/v1/openapi.yaml` ([source](../crates/control/openapi.yaml)).

Paths below are relative to `/api/v1` unless shown in full. Prometheus uses `/metrics` at the server root.

| To know | Ask |
|---|---|
| What is happening now | `GET /programs` |
| [Live state snapshots](#live-state) | `GET /api/v1/events` (WebSocket) |
| [What is wrong now](#alarms) | `GET /alarms` |
| [What happened, and when](#events) | `GET /events/history`, or `GET /events/stream` to receive it live |
| Numbers over time | [`GET /metrics`](#prometheus) |
| The configuration in use | `GET /programs/{id}/config`. It names the variables that hold addresses and keys, never their values |
| Versions, and what the machine can encode | `GET /info`, `GET /programs/{id}/info` |

## Commands

Every command answers with the new state of the program.

| Method and path | Body | Effect |
|---|---|---|
| `GET /programs`, `GET /programs/{id}` | | State |
| `POST /programs/{id}/start`, `/stop` | | All destinations on or off air. Input and encoder keep running. A stop [survives a restart](#after-a-restart) |
| `POST /programs/{id}/contingency` | `{"mode": "force_slate"}` | `force_slate`, `force_live`, or `auto`. With automatic recovery, `force_live` holds even without input and repeats the last picture |
| `PATCH /programs/{id}/delays` | `{"video_ms": 0, "audio_ms": 40}` | **Replaces both fields**: an omitted field resets to `0` |
| `PATCH /programs/{id}/output-buffer` | `{"enabled": true, "ms": 50}` | Turns the [output buffer](#output-buffer) on or off. **Replaces the setting**: an omitted `ms` resets to `50` |
| `POST /programs/{id}/destinations/{dest}/{action}` | | `start`, `stop`, or `reconnect` one destination. `reconnect` does nothing to one that is stopped |
| `PATCH /programs/{id}/audio/matrix` | see below | Changes one gain on air |
| `GET /programs/{id}/audio/mapping` | | The mapping on air ([below](#audio-mapping)) |
| `PUT /programs/{id}/audio/mapping` | see below | Replaces whole mappings of **listed** destinations; omitted ones keep theirs |
| `DELETE /programs/{id}/audio/mapping` | | Goes back to the program file |

Bring the commentary (channel 5) down 6 dB on the left side of one destination, over 200 ms:

```bash
curl -X PATCH -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/matrix \
  -d '{"destination_id": "rtmp-primary", "input_channel": 5, "output_channel": 1,
       "gain_db": -6, "muted": false, "ramp_ms": 200}'
```

`output_channel` is 1 for left and 2 for right. `track` chooses the track, from 0. Only `track` may be left out. A muted channel leaves the mapping, and its gain is not kept.

The answer means that the engine accepted the command. A start answers `connecting`, a slate answers before the picture changes, and a saved mapping may still say `saving`: read the state again to see the result.

To record who sent a command, add the header `X-BME-Operator` with a name of up to 64 characters. It appears as `operator` in the event `command_forwarded`. Nobody checks the name.

### HTTP responses

Every refusal has an `error` in English, for people, and a `code` that never changes, for programs.

| Status | `code` | Meaning | Operator action |
|---|---|---|---|
| 401 | `unauthorized` | Missing or incorrect token | Verify the bearer token |
| 403 | `not_local` | No token is configured and the web page origin or host name fails the loopback check | Use a local address or configure a token |
| 404 | `program_not_found`, `destination_not_found` | Unknown program or destination | Check both IDs |
| 409 | `mapping_changed` | Somebody else changed the [audio mapping](#audio-mapping) since you read it. Nothing changed | Read it again |
| 409 | `program_mismatch` | `X-BME-Program-Id` header does not match the engine's program ID (direct engine `POST /v1/command` only; `bme-control` maps this mismatch to 502) | Verify the target engine URL and program ID |
| 422 | `command_rejected`, `invalid_body` | The engine rejected a value, or a field is missing, unknown, or of another type | Read the error and check the setting |
| 429 on upgrade or stream connection | `too_many_readers` | The WebSocket or event stream has reached its reader limit | Back off and consolidate subscribers |
| 502 / 503 | `engine_unreachable` / `engine_not_configured` | The engine is unreachable or returned an unexpected status such as 503 shutting down (502), or has no engine address configured (503) | Check its address, identity and availability. Read back the state before retrying |

Malformed JSON, wrong HTTP methods, oversized bodies, and unsupported media types also return JSON error objects (`400` `bad_request`, `405` `method_not_allowed`, `413` `body_too_large`, `415` `not_json`). See [Troubleshooting](troubleshooting.md#api-and-control).

## Sound and picture

Each online program exposes `engine.status.audio_peak_dbfs` in `GET /api/v1/programs`. The engine exposes the same array directly in `GET /v1/status`. Index 0 is program channel 1. Each value is the sample peak in dBFS of the latest 48 kHz bus block after contingency muting and before destination gains. Silence has a floor of −120 dBFS. An older engine may provide an empty array. Polling can miss transients. These values are instantaneous telemetry, with no automatic corrective action.

The state of each program has `input_sync`, which says how well the input keeps time:

| Field | Meaning |
|---|---|
| `av_offset_ms` | Distance between sound and picture that the engine adds right now. Positive: the sound is late. The delays you configured are not included |
| `jitter_ms` | How uneven the arrivals of the last second were |
| `level` | `attention` from 20 ms apart (or one frame, if longer) or with arrivals 50 ms uneven; `alert` from twice that offset (never jitter alone). It returns to `steady` after 5 calm seconds, and every change is in the log |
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
| `lowest_margin_ms` | Shortest wait since the buffer or delays were set (after the 5 s warm-up). Close to 0: make it longer. Negative: something left late. `null` until measured |
| `late_units_total` | Frames and sound blocks that left late because the buffer was too short. The log has an `output_late` line, at most one every 10 s |
| `swing_ms` | How uneven the encoder delivered in the last minute: slowest minus fastest unit of the worst stream, before the buffer. **Measured even while it is off**, to show whether you need it |
| `highest_swing_ms` | The highest since the start or since the buffer or the delays were set. Losing the input counts too |

Arrivals during the first 5 s of engine uptime are skipped (warm-up window), so `swing_ms`, `highest_swing_ms`, `holding_ms`, `lowest_margin_ms`, and `late_units_total` start measuring after 5 s. Like the delays, the setting goes back to the program file after a restart.

## SRT connections

`input_srt`, and `srt` in each SRT destination, show the health of the connection, measured once per second. They are absent while nothing is connected.

| Field | Meaning |
|---|---|
| `rtt_ms` | Time for a packet to go and come back |
| `latency_ms` | The SRT window agreed by both sides |
| `packets_lost`, `packets_retransmitted` | Lost on the way and asked for again. Normal on the internet |
| `packets_dropped` | Came too late, or never: a visible or audible fault |

The counters start again with each connection.

## Audio mapping

Any program channel can go to any position of any destination, and one command changes them all. Here channel 8 goes to position 1, and channel 3 to position 2:

```bash
curl -X PUT -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/mapping \
  -d '{"if_revision": "6d0c1f0a9be2b471", "destinations": [{"id": "rtmp-primary", "tracks": [
        {"L": [{"channel": 8, "gain_db": 0}], "R": [{"channel": 3, "gain_db": 0}]}]}]}'
```

- Each track in `tracks` accepts **only** `L` and `R` (unknown fields are rejected with `422`, so omit `name`, `codec`, and `bitrate_kbps` from program YAML). Position 1 is `L` of the first track, 2 is its `R`, 3 is `L` of the second track, and so on.
- Each destination in the list gets a **whole new mapping**. Send all of its tracks, with both sides; `[]` is silence. Destinations that are not in the list stay as they are.
- Everything changes in the same instant, with a crossfade of `ramp_ms` (optional, 20 by default). If anything in the command is wrong, nothing changes.
- `if_revision` is optional: the `revision` that you read. If the mapping is another by now, nothing changes and the answer is `409`. Without it, the last edit wins.
- The number of tracks is fixed by the program file.

`GET` asks the engine and answers with `storage`, `revision`, and the same `destinations`. The `revision` changes with every channel or gain. To change something, edit `destinations` and send only that back. A muted channel is not in the list.

| `storage` | After a restart |
|---|---|
| `saved` | The mapping comes back by itself |
| `saving` | Being written, usually for a few milliseconds |
| `failed` | It would be lost: the directory cannot be written. The log says why |
| `disabled` | It would be lost: the engine has no `BME_STATE_DIR` |

This covers the changes of single gains too. Delays and the slate still go back to the program file.

**If you edit the audio of a destination in the program file, the file wins** and the conflicting destination is ignored with a warning. Unreadable or unknown-version mapping files survive startup unchanged and report `failed` until an explicit edit saves the active mapping. Incompatible entries inside a valid snapshot are ignored with a warning and dropped when the active mapping is saved.

## After a restart

**What the operator stopped never comes back by itself.** This is fixed. Only `start` puts it back on air, after a crash as after a normal restart. The answer to a stop comes after the stop is on disk, so not even a crash right after it undoes it. If the disk takes longer than 1 s, the answer says `stops: saving` instead of `saved`. An engine that is already ending refuses the command.

**What was on air comes back by itself** when the engine crashes, fails, or the machine restarts. [`on_restart: stay_off_air`](configuration.md#on_restart) in the program file makes it wait for the operator instead. `--off-air` does the same for one start.

`recovery`, in the state of each program, says how this stands:

| Field | Meaning |
|---|---|
| `on_restart` | The setting in use |
| `stops` | `saved`: the stops survive a restart. `failed` or `disabled`: they would not, and there is an [alarm](#alarms) |
| `previous_run.result` | How the last run ended: `clean`, `failed` (with the `error`), `interrupted` (killed, crashed, or no power), or `unknown` for the first one |

- The container image keeps this in `/app/state`. Without a volume there, it survives restarts of the same container, but not a new container.
- If the file exists and cannot be read, **every destination stays off air** until the operator decides, because nobody knows which ones were stopped. The log says `stopped_destinations_unreadable`.
- Something outside must restart the process: `restart: unless-stopped`, as in the Compose example.

## Alarms

`GET /alarms` lists everything that is wrong now, in every program, and an empty list means that all is well. Each alarm has its `code`, `severity`, `reason`, `since_ms`, and the `destination` when it is about one. The same list is in the state of each program and in the metric `bme_alarm_active`.

| `code` | Severity | Meaning |
|---|---|---|
| `engine_unreachable` | critical | The engine does not answer |
| `input_lost` | critical | No pictures arrive |
| `not_live` | critical | The outputs show the slate or a frozen picture. `warning` when the operator asked for the slate |
| `destination_down` | critical | Off for more than 3 s, although nobody stopped it. `warning` until the first failure, as for a listener that waits for its first receiver |
| `input_degraded` | warning | Sound is missing under a live picture, or the format is wrong |
| `input_sync` | warning, critical | [Sound and picture](#sound-and-picture) drift apart, while the input is on air |
| `state_not_saved` | warning | A restart would lose the audio mapping (including disabled storage), or the disk takes more than 1 s to save it |
| `stops_not_saved` | warning, critical | Stopped destinations may lose their state after restart (`warning` for disabled storage, `critical` for failed storage). Also `warning` when the disk takes more than 1 s to save them |

An alarm ends after 3 s without the problem, so a signal that comes and goes is one alarm and not a hundred (`input_sync` takes 8 s total: 5 s calm in `SyncAlarm` plus 3 s here).

## Events

Everything that the engines log is also an event: alarms that begin and end, changes of destinations, commands, sessions of the input.

```json
{"id": 318, "at_ms": 1798575257125, "level": "ERROR", "type": "alarm_raised", "program": "pgm1",
 "details": {"code": "destination_down", "severity": "critical", "destination": "rtmp-a",
             "reason": "connection refused", "since_ms": 1798575254001}}
```

| `type` | When |
|---|---|
| `alarm_raised`, `alarm_cleared` | An [alarm](#alarms) begins or ends. The end has `duration_ms`. For `engine_unreachable` they come from this service, because a dead engine cannot report itself. An alarm that goes from `warning` to `critical` is raised again |
| `destination_state` | A destination connects, streams, reconnects, or stops |
| `contingency` | The outputs change between live, frozen picture, and slate |
| `input_sound`, `input_sync` | Tracks without sound, distance between sound and picture |
| `ingest_session_ended` | The sender left, and why |
| `command`, `command_forwarded` | An operator command, at the engine and at this service |
| `engine_started`, `engine_stopped` | With `previous_run` at the start |
| `engine_online`, `engine_unreachable` | This service gained or lost an engine |

Others exist and may be added: ignore the ones you do not know.

**History.** `GET /events/history?after=0&limit=200` gives a page, oldest first. For the next one, send back its `next_after` as `after`, and its `run_id`. The last 2,000 events are kept in memory, up to 16 MiB; `missed` says how many are gone. They outlive a crash of the engine, but not of this service. When it returns it reads again what the running engines still have.

**Live.** `GET /events/stream` sends the same events as they happen, as server-sent events:

```bash
curl -N -H "$AUTH" $API/events/stream
```

Each message carries `id: <run_id>.<id>`. After a disconnection, send that value in the header `Last-Event-ID` and you get what came in between. Browsers do that by themselves when the connection falls, but [not after an error status](dashboard.md#the-event-stream). If part of it is no longer kept, a message of type `missed` says how many events are gone.

**This service warns nobody.** It says what is wrong; a separate program decides who hears about it. That program must also notice when this one stops answering.

## Live state

`GET /api/v1/events` is a WebSocket with the complete state, at the connection and after changes, at most twice per second. It may skip short states: use the events for those. It allows 64 readers, as the event stream does, and then answers 429. Browsers cannot send the token to a WebSocket, so they need a server in between. Never put the token in an address.

## Bitfocus Companion

There is no dedicated module yet. The *Generic HTTP Requests* connection sends the commands above, with the `Authorization` header.

## Prometheus

`GET /metrics`, with the same token. The ones worth an alert:

| Metric | Alert when |
|---|---|
| `bme_engine_up` | 0 |
| `bme_program_ingest_locked` | 0: no healthy input |
| `bme_alarm_active` | present, with `alarm`, `severity`, and `destination`: one rule covers all the [alarms](#alarms) |
| `bme_contingency_freeze_active` | 1 during confirmed freeze |
| `bme_audio_encoder_drops_total` | Audio blocks dropped in pre-AAC queues ([troubleshooting](troubleshooting.md#audio-and-sync)) |
| `bme_contingency_slate_active` | 1: viewers see the slate |
| `bme_destination_state` | `state="streaming"` is 0 (one series per state: `stopped`, `connecting`, `streaming`, `reconnecting`, `stopping`; `1` for current, `0` otherwise) |
| `bme_ingest_frames_dropped_total`, `bme_ingest_audio_late_total`, `bme_destination_dropped_units_total` | increasing |
| `bme_audio_clipped_samples_total` | increasing: the mix is too loud |
| `bme_output_late_units_total` | increasing: the output buffer is too short |
| `bme_input_sync_level` | `2` (`0` steady, `1` attention, `2` alert): sound and picture are drifting apart |
| `bme_input_av_offset_ms` | Magnitude of engine-added A/V offset in ms (`abs().round()`; sign is dropped, unlike JSON `input_sync.av_offset_ms`) |

`bme_input_srt_packets_dropped` and `bme_destination_srt_packets_dropped` count packets that the network lost for good since the connection began. If they grow, use a longer SRT `latency`: about four times `rtt_ms`.

`bme_ingest_frames_dropped_total` counts frames rejected for excessive lead (`> 3 s`), frames that arrived past `input.reserve_ms` (which may still be accepted if their slot is free), and frames dropped from full raw queues. It does not count single frames skipped to follow a fast sender clock. `audio_peak_dbfs`, `recovery.*`, `srt.latency_ms`, and `srt.packets_retransmitted` are not exported to Prometheus.

## The engine's own API

Each engine also answers on its own port (`127.0.0.1:9100` by default): `GET /v1/status`, `GET /v1/config`, `GET /v1/info`, `GET /v1/events`, `POST /v1/command`, and `GET /healthz`. Beyond the local machine, both services refuse to start without `BME_API_TOKEN`. Only `/healthz` is open on either service.

## Integration and failure contract

- Use the v1 paths and tolerate new JSON fields.
- Read program, ingest, contingency, and destination states separately. A healthy HTTP endpoint only proves the process answered.
- Treat a missing `audio_peak_dbfs` array on an older engine as no measurement.
- Read `liveness.contingency_freeze_active` alongside `contingency_slate_active`; `false` on a legacy peer cannot establish live video.

```bash
curl --fail-with-body -H "$AUTH" "$API/programs/pgm1"
curl --fail-with-body -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"mode":"force_live"}' "$API/programs/pgm1/contingency"
```

The second command releases manual recovery when pictures are available. In automatic recovery it pins live until an explicit `auto`. Verify the returned mode and subsequent snapshot. For direct engine writes supply `X-BME-Program-Id: pgm1` on POST /v1/command. A mismatch returns 409 before any change. The controller retains its preliminary status check for older engines that ignore this optional header. Upgrade engines before relying on this header. For 0.3.1, upgrade control first so it recognizes the new `stops_not_saved` alarm code.

See [HTTP responses](#http-responses) for status codes and recovery steps.

After a timeout, read the state before you try again: the command may have worked. Within v1, fields, event types, and alarm codes may be added, and are never renamed or removed. A test checks that every operation of the OpenAPI document exists.
