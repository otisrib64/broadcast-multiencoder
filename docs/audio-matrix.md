# Audio matrix

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/audio-matrix-dark.svg">
  <img src="images/audio-matrix-light.svg" alt="Eight program channels feeding three destinations, each with its own mix">
</picture>

A program has up to 64 **discrete** channels: mono signals with a number and a name, never treated as surround. Each destination has its own mix, made of gains from program channels to left and right:

```yaml
destinations:
  - id: youtube-pt
    # …
    tracks:
      - name: "Stadium + commentary PT"
        codec: aac
        bitrate_kbps: 192
        L: [ { channel: 1, gain_db: 0 }, { channel: 5, gain_db: -3 } ]
        R: [ { channel: 2, gain_db: 0 }, { channel: 5, gain_db: -3 } ]
```

| To get | Write |
|---|---|
| A stereo pair | `L: [3]`, `R: [4]`, both at 0 dB |
| Mono on both sides | the same channel in `L` and `R` |
| Sound plus commentary | two channels on each side, with their gains |
| Every channel, untouched | `audio_format: aac-4x2` or `aac-8x2`, SRT only |

## On air

`PATCH …/audio/matrix` ([API](api.md#commands)) changes one gain with a linear ramp. Nothing restarts and nothing clicks.

`PUT …/audio/mapping` ([API](api.md#audio-mapping)) replaces the whole mapping in one command: any channel to any position, all at the same instant. It comes back after a restart.

## Rules

- Mixing runs in 32-bit floating point, so nothing clips inside.
- What goes above full scale is clipped at the encoder, counted, and logged.
- There is no automatic gain, limiter, compressor, or loudness correction. Two channels at 0 dB add up: leave room.

The end-to-end tests give each channel its own tone and look for exactly the expected tones, at the expected level, in every output.
