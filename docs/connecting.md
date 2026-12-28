# Connecting your equipment

What to type on each side. The engine's side was tested; the menus of other products come from their manuals, linked below, and **were not tested with this engine yet**. [Tell us](../CONTRIBUTING.md) what worked.

## Three traps

- **Latency has two units.** This engine, vMix, and most hardware use milliseconds. OBS and FFmpeg use *microseconds* in the address: 300 ms is `latency=300000` there, and `latency=300` here.
- **One side calls, the other waits.** `caller` on one end means `listener` on the other. The side that waits needs its UDP port open in the firewall.
- **The passphrase must be the same on both ends**, from 10 to 79 characters. When it differs, SRT refuses the connection without saying why.

## Sending to the engine

The examples use a server at `192.0.2.10` whose program listens on UDP port 9001.

### OBS Studio

*Settings → Stream*, service **Custom**, and leave the stream key empty:

```
srt://192.0.2.10:9001?mode=caller&latency=300000&passphrase=your-passphrase
```

Set OBS to 1920×1080, 59.94 fps, 48 kHz audio, and a 2 s keyframe interval. In the program file: `format: 1080p5994`. [OBS guide](https://obsproject.com/kb/srt-protocol-streaming-guide)

### FFmpeg

FFmpeg does not keep an even pace when it reads a file: it strays by up to 0.5 s from its own clock. The engine keeps sound and picture together (at most 10 ms apart in our test), but skips a frame every few seconds. For a test, that is fine. For anything on air, use an encoder with a steady clock.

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

Use `protocol: rtmp`. The address goes in `url_env` and the stream key in `key_env`, never together. `rtmps://` addresses are encrypted, and the server's certificate is checked:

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
| Waits (`listener`) | Have an open port. The engine calls: `srt://receiver:9001?mode=caller&latency=300` |
| Calls (`caller`) | Call the engine, which waits: `srt://:9001?mode=listener&latency=300` |

In a container, a port on which the engine waits must also be in `ports:` with `/udp`.

To check the output without a hardware receiver, stop the real one and run this in its place:

```bash
ffplay "srt://0.0.0.0:9001?mode=listener&latency=300000&passphrase=your-passphrase"
```

The channels leave as stereo AAC tracks, in order ([why](outputs-srt-rtmp.md#srt)). A receiver that shows only the first track plays channels 1 and 2: choose the others in its audio settings.

## It does not connect

| You see | Look at |
|---|---|
| `input_last_frame_age_ms` stays `null`, slate on air | Firewall, UDP port, who calls whom, passphrase |
| Input connects and drops every 8 s | Data without decodable video: wrong codec, or no keyframes |
| `Unacceptable TLS certificate` | The address is not the platform's, or something intercepts the connection |
| `'publish' cmd failed` | The server answered and refused: wrong or expired stream key |
| Sound on the wrong channel | PID order: run `ffprobe` on the sender |
