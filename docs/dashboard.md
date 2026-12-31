# Build a dashboard

The encoder has no screen. A dashboard is a separate program that asks `bme-control` over HTTP. If the dashboard or `bme-control` stops, the programs stay on air.

This guide follows the order of the work. The [API reference](api.md) explains each field, [openapi.yaml](../crates/control/openapi.yaml) generates types and clients, the [glossary](glossary.md) explains the broadcast terms, and [examples/api](../examples/api/README.md) has a small page and a terminal program that already do most of what follows.

```bash
export API=http://127.0.0.1:8080/api/v1
export AUTH="Authorization: Bearer $BME_API_TOKEN"
```

## 1. Put a small server in between

```mermaid
flowchart LR
  B[Browser] --> S[Your server<br/>holds the token]
  S --> C[bme-control]
  C --> E1[Engine 1]
  C --> E2[Engine 2]
```

A browser cannot use the API directly when it has a token:

- `bme-control` sends no CORS headers, so a page from another address cannot read the answers.
- A browser cannot add the token to a WebSocket or an event stream, and the token is never accepted in the address.

Your server adds the token, passes on only the paths that you chose, and is the place for user accounts and HTTPS. `bme-control` has one token for everybody. To know later who sent a command, let your server add the name of the user in the header `X-BME-Operator`: it appears in the event `command_forwarded`. [server.mjs](../examples/api/server.mjs) does this in some 140 lines.

## 2. Fill the first screen

One request has everything, for all programs:

```bash
curl -H "$AUTH" $API/programs
```

```json
[{
  "id": "pgm1",
  "name": "Main program",
  "channel_count": 8,
  "channels": {"1": "Stadium L", "2": "Stadium R", "5": "Commentary"},
  "destinations": [{"id": "rtmp", "protocol": "rtmp", "video_bitrate_kbps": 6000, "transport_bitrate_kbps": null}],
  "engine": {
    "link": "online",
    "status": {
      "contingency_mode": "auto",
      "ingest_health": {"status": "locked"},
      "liveness": {"contingency_slate_active": false, "contingency_freeze_active": false},
      "destinations": [{"id": "rtmp", "state": {"state": "streaming"}, "failures_total": 0}],
      "audio_peak_dbfs": [-19.9, -20.0, -19.9, -20.0, -20.0, -19.9, -19.9, -19.9],
      "alarms": []
    }
  }
}]
```

The real answer has more fields. **Look at `engine.link` first.** Only `online` has a `status`; with `unreachable` or `not_configured` you know nothing about the program, and the screen must say so.

The paths in this table start at `engine.status`.

| The operator asks | Field | Show |
|---|---|---|
| Is the real picture on air? | `liveness.contingency_slate_active`, `liveness.contingency_freeze_active` | Both `false`: live, green. Slate or frozen picture: red. Amber if the operator asked for the slate (`contingency_mode` is `force_slate`) |
| Does the signal arrive? | `ingest_health.status` | `locked` green, `degraded` amber with its `reason`, `lost` red |
| Does it go out? | `destinations[].state.state` | `streaming` green, `connecting` amber, `reconnecting` red with `attempt` and `last_error_redacted`, `stopped` gray |
| Is there sound? | `audio_peak_dbfs` | One bar per channel; the first is channel 1 |
| Are sound and picture together? | `input_sync.level` | `steady` green, `attention` amber, `alert` red. `av_offset_ms` above 0: the sound is late |
| Is the network good? | `input_srt`, `destinations[].srt` | `packets_dropped` that grows is a visible or audible fault. Absent for RTMP and while nothing is connected |
| What is wrong? | `alarms` | The `reason`, `critical` first |
| Would a restart lose something? | `recovery.stops`, `audio_mapping.storage` | Anything other than `saved` or a short `saving` is a warning |

Four traps:

- **`stopped` is not a fault.** An operator took it off air, and it never comes back by itself. Draw it differently from `reconnecting`.
- **`locked` does not mean that there is something to see.** A black picture and silent sound are a good signal for the engine. Keep the sound bars next to it.
- **With automatic recovery, `force_live` without input repeats the last picture**, and the slate and freeze fields are both `false`. Never show green while `ingest_health` is `lost`.
- **`since_ms` has two meanings.** In `ingest_health` it is how long the loss lasts. In `alarms` and in `engine` it is the moment it began, in Unix milliseconds.

`channels` has the names of the sound channels, also while the engine is away. A channel without a name is not there: show its number.

## 3. Keep it current

Ask for `/programs` once per second. That is enough for most dashboards, needs no code for reconnection, and `bme-control` answers from memory without disturbing the engines.

| Instead, use | When |
|---|---|
| WebSocket `GET /events` | Many programs or many screens. It sends the same list after each change, at most twice per second. With no engine online it can stay silent for long, so ping it to know that it is alive |
| Event stream `GET /events/stream` | A list of what happened, or messages to somebody. A state can come and go between two readings of `/programs`; an event is not skipped |

Open one connection in your server and share it among the browsers: each kind accepts 64 readers, then answers 429.

### The event stream

```bash
curl -N -H "$AUTH" $API/events/stream
```

```text
id: 1798713738105.2
data: {"id":2,"at_ms":1798713738107,"level":"INFO","type":"engine_online","program":"pgm1","details":{"program":"pgm1"}}
```

- **After a disconnection,** send the last `id` in the header `Last-Event-ID`, or as `?run_id=1798713738105&after=2`. You get what came in between.
- **A browser gives up after an error status.** `EventSource` tries again by itself when the connection falls, but not after a 502 from your server, which is what it gets while `bme-control` restarts. When `readyState` is `CLOSED`, open a new one with `run_id` and `after`.
- **A message of type `missed`** says how many events are gone for good. Read `/programs` again.
- **Silence is measured.** An idle stream carries a comment line about every 15 s. If nothing comes for 25 s, connect again.
- **When the first number of the `id` changes, `bme-control` restarted.** It reads the engines again and repeats events that you may already have. Do not send messages about them twice: `at_ms` keeps the original time.
- Order by `id`, not by `at_ms`. Events of several engines arrive a little out of time.

## 4. Never show old data as if it were new

A frozen number that looks alive is the worst fault of a dashboard.

| What stopped | How you know | Show |
|---|---|---|
| The input | `ingest_health` is `lost` | The rest is valid. Commands work |
| An engine | `engine.link` is `unreachable`, within about 2 s | "State unknown" for that program, without bars and numbers. Its other alarms leave the list, because nobody can check them |
| `bme-control` | Your request fails | Everything gray, with the time of the last answer. The programs are probably still on air: do not write "off air" |
| Your server or the network | The browser gets no answer for 5 s | The same |

`GET /healthz` answers without a token, and only proves that `bme-control` runs. It says nothing about the programs.

## 5. Send commands

```bash
curl -X POST -H "$AUTH" $API/programs/pgm1/destinations/rtmp/stop
```

The answer is the program, as in step 2. Three rules:

1. **Show what the engine says, not what you asked for.** Disable the button, wait for the answer, and draw the state that came.
2. **`200` means accepted.** A start answers `connecting`. A slate answers before the picture changes. Follow it in the next readings.
3. **After a time-out or a 502, read the state before you try again.** The command may have worked. `bme-control` takes up to 4 s: wait at least 6 s.

| Command | Ask the operator first | Twice in a row | Watch out |
|---|---|---|---|
| `start`, of a program or a destination | Yes: it goes on air | Harmless | |
| `stop`, of a program or a destination | Yes | Harmless | Stays stopped after a restart, if `recovery.stops` is `saved` |
| `reconnect` | Yes: the viewers of that destination see a cut | Cuts again | Answers 200 and does nothing if the destination is stopped. Hide the button |
| `contingency` | Yes | Harmless | `force_slate` and, with automatic recovery, `force_live` stay until you send `auto`. With [manual recovery](contingency.md), `force_live` brings the live picture back once |
| `delays` | Yes: sound and picture jump | Harmless | A value that you leave out becomes 0. Send both |
| `output-buffer` | Yes: a cut of about 0.3 s | Harmless | If you leave out `ms`, it becomes 50 |
| `audio/matrix` | No | Harmless | See below |
| `audio/mapping`, `PUT` and `DELETE` | Yes | Harmless | See below |

**When a command is refused,** the answer has an `error` in English, for people, and a `code` that never changes, for your program: `{"error": "program 'x' not found", "code": "program_not_found"}`. Translate by the `code`, and show the `error` for one that you do not know. [All codes](api.md#http-responses).

## 6. Sound

**Bars.** `audio_peak_dbfs` has the level of each channel before the mix of each destination. 0 is the maximum and −120 is silence. Draw from −60 to 0, or everything looks loud. With one reading per second you see that there is sound and about how much; it is not a meter for measuring. If `liveness.audio_clipped_samples_total` grows, the mix of some destination is too loud even with the bars in green.

**One fader.** `PATCH audio/matrix` changes one channel on one side of one destination:

```bash
curl -X PATCH -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/matrix \
  -d '{"destination_id": "rtmp", "input_channel": 5, "output_channel": 1, "gain_db": -9, "muted": false, "ramp_ms": 200}'
```

Every field is required, except `track`. `output_channel` is 1 for left and 2 for right. A muted channel leaves the mapping and its gain is forgotten: keep the old value in the dashboard to bring it back. While the operator drags the fader, send a few values per second, one after the other.

**The whole patch.** `GET audio/mapping`, change what you need, and `PUT` back only the destinations that changed:

```bash
curl -X PUT -H "$AUTH" -H 'Content-Type: application/json' $API/programs/pgm1/audio/mapping \
  -d '{"if_revision": "6d0c1f0a9be2b471", "destinations": [{"id": "rtmp", "tracks": [{"L": [{"channel": 3, "gain_db": 0}], "R": [{"channel": 4, "gain_db": 0}]}]}]}'
```

Each destination in the list gets a completely new mapping, and `[]` is silence. `if_revision` is the `revision` that came with the `GET`. If somebody else changed the sound in between, nothing changes and the answer is 409 with the code `mapping_changed`: read again, show what is different, and let the operator decide. Without `if_revision`, the last one wins and nobody is told.

## 7. Messages when something breaks

`bme-control` warns nobody. A program of yours follows the event stream and acts on `alarm_raised` and `alarm_cleared`, or Prometheus reads [`/metrics`](api.md#prometheus).

- Watch `bme-control` too: if it stops, there are no alarms at all.
- An engine that starts raises `input_lost` and `not_live` until the first picture. Wait a few seconds before you wake somebody.
- When an engine disappears, its alarms leave the list without `alarm_cleared`. They are unknown, not solved.

## 8. Try it before a live show

Use a test program, never one on air. Provoke each case and look at the screen:

- [ ] Stop the sender: the input is lost and the slate or the frozen picture appears. Start it: all well again.
- [ ] Stop the receiver of one destination: only that one reconnects.
- [ ] Stop a destination with your button, and restart the engine: it must still be `stopped`.
- [ ] Force the slate and send `auto`.
- [ ] Stop the engine: "state unknown", with no number that looks alive.
- [ ] Stop `bme-control`: everything gray. Start it: the page and the list of events come back by themselves.
- [ ] Cut the network of the browser: gray after 5 s.
- [ ] Send a command with the wrong token and one with a missing field: the error reaches the operator.
