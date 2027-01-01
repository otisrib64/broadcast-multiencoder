# Connecting your equipment

What to type on each side. The engine's side was tested; the menus of other products come from their manuals, linked below, and **were not tested with this engine yet**, except [OBS as the receiver](#obs-as-the-receiver). [Tell us](../CONTRIBUTING.md) what worked. For term definitions, see the [glossary](glossary.md).

## Three traps

- **Latency has two units.** This engine, vMix, and most hardware use milliseconds. OBS and FFmpeg use *microseconds* in the address: 300 ms is `latency=300000` there, and `latency=300` here.
- **One side calls, the other waits.** `caller` on one end means `listener` on the other. The side that waits needs its UDP port open in the firewall.
- **The passphrase must be the same on both ends**, from 10 to 79 UTF-8 bytes (engine error text says `"characters"`). When it differs, SRT refuses the connection without saying why.

## Sending to the engine

The examples use a server at `192.0.2.10` whose program listens on UDP port 9001.

### OBS Studio

*Settings → Stream*, service **Custom**, and leave the stream key empty:

```
srt://192.0.2.10:9001?mode=caller&latency=300000&passphrase=your-passphrase
```

Set OBS to 1920×1080, 59.94 fps, 48 kHz audio, and a 2 s keyframe interval. Notice that OBS puts `passphrase=` in the URL, whereas `bme-engine` keeps passphrases in `passphrase_env`. In the program file: `format: 1080p5994`. [OBS guide](https://obsproject.com/kb/srt-protocol-streaming-guide)

### FFmpeg

FFmpeg does not keep an even pace when it reads a file: it strays by up to 0.5 s from its own clock. The engine keeps sound and picture together (at most 10 ms apart in our test), but skips a frame every few seconds. Passing `-re` helps pace file replay in tests, though FFmpeg is still not a substitute for an encoder with a steady hardware clock on air.

### vMix

In the SRT settings of an output: type **Caller**, hostname `192.0.2.10`, port `9001`, latency `300`, and the passphrase. The hostname goes alone, without `srt://`. [vMix manual](https://www.vmix.com/help30/SRTStreaming.html)

### Hardware encoders

| Setting | Value |
|---|---|
| Container | MPEG-TS over SRT |
| Video | H.264 or H.265, 4:2:0 or 4:2:2, 8 or 10 bits. [What decodes where](hardware.md#input-formats) |
| Audio | AAC or MPEG-1/2 Audio, 48 kHz. Several channels go as several tracks |
| Keyframe interval | 1 to 2 s: the picture appears at the first keyframe |

The engine numbers the tracks by ascending PID. Check with `ffprobe` what your encoder really sends before writing the `audio_map`.

## Receiving from the engine

### YouTube, Facebook, Twitch, and others

Use `protocol: rtmp` (`ertmp` for H.265/AV1 has not been tested on YouTube yet; see [Which codec goes where](outputs-srt-rtmp.md#which-codec-goes-where)). The address goes in `url_env` and the stream key in `key_env`, never together. `rtmps://` addresses are encrypted, and the server's certificate is checked:

```
PGM1_RTMP_A_URL=rtmps://a.rtmps.youtube.com:443/live2
PGM1_RTMP_A_KEY=your-stream-key
```

YouTube also takes a **backup** stream, with the same key at another address. Make it a second destination:

```
PGM1_RTMP_B_URL=rtmps://b.rtmps.youtube.com:443/live2?backup=1
```

Without `?backup=1`, YouTube took both streams for the main one and warned about it in Studio.

Copy the address from the platform's own page, since it can change. For YouTube, keep `gop_frames: 120` (2 s at 59.94) and `rate_control: cbr`; [its page](https://support.google.com/youtube/answer/2853702) lists the bitrates.

### SRT receivers

| Receiver | It should |
|---|---|
| Waits (`listener`) | Have an open port. Set the engine's `url_env` to `srt://receiver:9001?mode=caller&latency=300` (plus `passphrase_env` if encrypted) |
| Calls (`caller`) | Receiver calls the engine. Set the engine's `url_env` to `srt://:9001?mode=listener&latency=300` (plus `passphrase_env` if encrypted) |

In a container, a port on which the engine waits must also be in `ports:` with `/udp`.

#### OBS as the receiver

**One destination per OBS, with one stereo mix, chosen with the [audio mapping](audio-matrix.md).** OBS plays a single track of each source. With `aac-4x2` it came back from each disconnection on another track: channels 1–2, then 7–8, then 3–4. A destination with one track always came back right, and a change of channels on air was heard in OBS without touching it.

Let OBS call. In the program file, a destination with `tracks`, and `srt://:9001?mode=listener&latency=300` in its `url_env`. In OBS, add a **Media Source**, clear *Local File*, and set:

| Field | Value |
|---|---|
| Input | `srt://192.0.2.10:9001?mode=caller&latency=300000` |
| Input Format | `mpegts` |
| Reconnect Delay | 2 s |

- **When the engine was killed**, OBS as the caller was back about 7 s later, in 6 of 6 times. With OBS as the listener, the new connection could fall once more, and the sound took up to about 13 s to return.
- **Two sources in the same OBS are not in sync with each other.** They were 3 to 72 ms apart, and it changed at each connection. If two languages must match, use one OBS for each.

Tested on 1 January 2027 with 0.3.1, OBS 32.1.2 on a Mac, and the engine in a virtual machine of the same computer: 720p59.94, short recordings, no encryption. Long hours and a real network are still to be tested.

To check the output without a hardware receiver, stop the real one and run this in its place:

```bash
ffplay "srt://0.0.0.0:9001?mode=listener&latency=300000&passphrase=your-passphrase"
```

The channels leave as stereo AAC tracks, in order ([why](outputs-srt-rtmp.md#srt)). A receiver that shows only the first track plays channels 1 and 2: choose the others in its audio settings.

## It does not connect

See [Troubleshooting](troubleshooting.md#input-and-ingest) for connection failures, ingest timeouts, TLS/RTMP publish errors, and audio PID ordering.
