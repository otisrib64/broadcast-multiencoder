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
- What goes above full scale is clipped at the mixer and counted in `audio_clipped_samples_total`.
- There is no automatic gain, limiter, compressor, or loudness correction. Two channels at 0 dB add up: leave room.

The end-to-end tests give each channel its own tone and look for exactly the expected tones, at the expected level, in every output.

## Embedded SDI

The experimental input uses GStreamer DeckLink video and embedded audio sources on the same sub-device. Select the profile and connector in Desktop Video before starting the engine. The host needs compatible drivers, runtime libraries, device permissions and a free capture input. A container also needs access to those resources. The plugin alone cannot provide them. Verify the index after hardware or profile changes.

Example input section swapping embedded channels 1 and 16 into program positions 2 and 1. Map all remaining positions explicitly for a full 16-channel bus.

```yaml
input:
  type: decklink
  device_number: 0
  video: { format: 1080p5994, color: bt709-limited }
  audio_map:
    - { track: 0, channel: 15, to: 1 }
    - { track: 0, channel: 0, to: 2 }
```

Capture requests 16 interleaved channels at 48 kHz. The plugin exposes 2, 8 or 16 channels and a device-dependent maximum. The SDK also describes larger counts on applicable hardware. Check the model, profile and source, including whether all groups actually contain PCM. [Blackmagic input API](https://sdk-doc.blackmagicdesign.com/decklink-sdk/DeckLinkAPI/interfaces/idecklinkinput.html) and [GStreamer source](https://gstreamer.freedesktop.org/documentation/decklink/decklinkaudiosrc.html)

The input map is read at startup. The engine converts to float, uses the audio clock servo, then routes the single track into the existing program bus. Use the live mapping API to select, reorder or mix bus channels for each destination. SRT `aac-8x2` carries all 16. RTMP takes one stereo pair. Physical SDI playout and card crosspoints are separate capabilities. Match the configured raster, cadence and scan to the incoming SDI. On loss the video source drops no-signal frames and resets the recovery counter. Verify cable pulls, rapid relock, field order, audio-only loss, channel permutation and simultaneous ports on real equipment.

## Qualification and priorities

| Priority | Work | Acceptance |
|---|---|---|
| High | 16-channel send and receive | Verify eight stereo AAC tracks independently on SRT, plus a separate physical receiver |
| High | Per-channel peak | Read all 16 positions through the [status API](api.md), compare different calibrated levels, mute and restore each in turn |
| High | Embedded SDI routing | Confirm channel identity on the physical connector, the bus and every destination through loss and restart |
| Study | Diagnostics, triggers and events | Define timing, confidence, history and operator controls before automation |
| Low | Cross-program routing and a 128-source matrix | Require isolated clocks, resource budgets and failure tests first |

Run `python3 tests/e2e/soak.py --encoder nvenc --channels 16 --seconds 97200 --fault-every 600 --deep-every 1 --out out/soak16` in the QA environment. First qualify one signal, then four isolated programs with accurate, fast, slow and interrupted senders. Use a dedicated generator and an independent receiver for the field run. Record versions, clocks, bitrate, CPU/GPU use, late audio, queue drops, memory and every injected fault. Cross the 26.5 h TS rollover. Repeat on the production receiver for several full events.

The analyzer inspects TS continuity, PCR and all eight AAC timelines. Deep checks sample tone identity and gain on all channels and measure flash/beep offset on the first audio pair. Fault windows are excluded from periodic content scoring. Separately inspect the last tone before loss, expected silence, first returned tone, channel order and offset after each recovery. Require no unexplained gaps, timestamp reversals, substitutions or level errors and absolute A/V error within the rig's 21 ms budget. Continuous per-channel PCM dropout analysis and per-pair flash markers remain qualification work.

## What synchronization would mean

For general definitions of drift (`ppm`), clock servo, and `FrameLock`, see the [glossary](glossary.md). Cross-program synchronization would require settling each property below:

- **A/V sync** measures the offset of the same event in picture and sound. Use a flash/beep at capture and after decoding. The current frame lock and audio servo operate inside one program.
- **Inter-source alignment** requires a common physical event or a shared time reference. Equal local timestamps from two containers can describe different instants. Measure correlation with a shared impulse on both sources.
- **Latency** is path delay. A fixed 40 ms difference can be corrected by buffering the faster path. Variable delay requires a bounded jitter budget. Current delays affect the whole program.
- **Clock domains** have different origins and rates. Translate each source timestamp into one reference timeline and identify discontinuities on reconnect. A common reference such as PTP or genlock requires verifying how the capture hardware timestamps samples.
- **Drift** changes the offset over time. A relative 100 ppm difference accumulates 360 ms in an hour. Measure the slope independently of fixed offset and packet jitter.
- **Resampling** adjusts sample count gradually when rates diverge. Keep all channels of a source phase-coherent. The current servo follows each input track's timestamps. A discontinuity calls for a new anchor, with a bounded recovery policy.

Before sharing audio across programs, measure skew and drift on two timestamped sources with independent clocks. Compare common-reference capture against timestamp translation and bounded resampling. Set an acceptable latency, phase error and failure radius before choosing a design.

## Deferred diagnostics and routing

Distinguish missing buffers from delivered digital silence. Study sample peaks and clipped runs, sustained abnormal levels, timestamp gaps, invalid samples and decoder errors separately. Validate false positives with intentional silence, quiet microphones and slate transitions. An event should identify program, source, channels, time, duration, evidence, cause or unknown, and recovery. Expose history and configurable thresholds, hold times and triggers through the API. Leave automatic corrective actions off by default. The operator or external controller decides.

Eight 16-channel inputs would yield 128 sources. A possible first experiment is a read-only, timestamped, bounded buffer per source with independent readers per program. Compare shared memory on one host and timestamped transport across hosts. Account for clock translation, copy cost, independent reader delays, access control and missing-source behavior. Test a stalled reader and source restart without disturbing other programs. Keep the current program-local matrix as the operational boundary.
