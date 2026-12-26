# Roadmap and limitations

## Status

The engine runs end to end and has survived 27 h of injected failures on a GPU. **It has not been on air yet.** Try it in parallel with what you use today, not instead of it.

## Engineering priorities

The [audio plan](audio-matrix.md#qualification-and-priorities) prioritizes 16-channel transmission and reception, per-channel API peaks and embedded SDI routing. The [video plan](video-roadmap.md) prioritizes 1080p59.94 and deinterlacing first, with universal format conversion as the long-term goal. The release pilot still requires field evidence.

## Next

| | Step | Done when |
|---|---|---|
| 1 | **27 h soak** on a GPU, with failures | **Done** on 25 December 2026 ([result](measurements.md#27-hours-with-failures)) |
| 2 | **Free audio mapping inside each program** ([how](#free-audio-mapping-inside-each-program)) | **Done**, in the next version: any of the 8 channels goes to any position of any output, on air, in one command, proven by a test |
| 3 | **Off-air pilot** with 8 audio channels, next to a production encoder, with a real SRT receiver | Several full events without intervention |
| 4 | **Audio telemetry and SDI routing** | Confirm 16 individual peaks and channel positions on a real DeckLink |
| 5 | **16 audio channels** per program ([what is missing](#and-then-from-8-to-16-audio-channels)) | All 16 arrive in the right place in the long tests |
| 6 | **AV1, H.264, and H.265 outputs** ([what is missing](#output-codecs-h264-and-av1-first)) | A program can use any of the three, tested from end to end |

`v1.0.0` comes after step 3.

Later, without a date: physical qualification of DeckLink capture, several GPUs and network cards, NDI, OMT, ST 2110, HDR, 4K, and 4:2:2 ([the big goals](../README.md#where-we-want-to-get)). Some of these names already parse in the configuration; the engine refuses them with a clear message.

### Free audio mapping inside each program

The focus is 4 programs with 8 audio channels each. Inside its own program, every channel can go to any position, for each destination. Example: channel 8 goes to position 1.

It works on air, in one command, through the [API](api.md#audio-mapping). The API shows the mapping in use, and it comes back after a restart. The end-to-end test `audio_mapping` sends the 8 channels out of order and checks every output, before and after a restart.

### After the pilot: an event API

Event triggers remain under study. Prioritize reporting and operator control. The encoder reports each event through the API, almost like a log, and any other system decides what to do with it: play a sound, light a lamp, send a message, or investigate later. The encoder itself does not need to sound anything.

A first sketch to discuss, on paper before any code:

| Question | Field | Example |
|---|---|---|
| What | `type` | `audio_lost`, `audio_returned`, `input_lost`, `destination_lost` |
| Where | `program`, `source`, `channels` | `pgm1`, `input`, `[5, 6]` |
| When | `at`, `duration_ms` | Date and time, and how long it lasted once it ends |
| How | `details` | The picture went on, two of eight channels stopped |
| Why | `cause` | `sender_disconnected`, `track_missing`, or `unknown` when the encoder cannot tell |

- **Live and history:** receive events as they happen, and ask for the recent ones afterwards.
- **Always reported:** every loss and every return. Whoever reads the API chooses which ones to use, so nothing is missed because of a forgotten setting.
- **Configurable:** what counts as an event. How long a failure lasts before it is reported (default 1 second), how long the signal is steady before it counts as returned (default 3 seconds), and which channels are watched for silence. Audio that **stops arriving** is a failure. Audio that **arrives silent** may be normal, so it is a different event, off until the user picks the channels.
- **Two ways to configure:** in the program file, read at startup, or by sending the setting through the API while it runs. Both have the same options, and the API shows the ones in use.

Today the API gives the current state and metrics, but no list of events, and it says nothing when the sound is lost and the picture goes on. Audio comes first, and the picture and the destinations use the same format.

### And then: from 8 to 16 audio channels

Each of the 4 programs goes from 8 to 16 channels, with the same free mapping and the same events. The engine already accepts 16 on input, and `aac-8x2` sends them over SRT as eight stereo tracks. The [CPU pilot](measurements.md#16-channel-srt-pilot-on-cpu-26-december-2026) exposed losses. Long qualification and a physical SRT receiver remain pending.

### Output codecs: H.264, H.265 and AV1

This is about the **output**. All three codecs have very high priority. Qualify each transport and receiver separately.

| Output codec | Today | Missing |
|---|---|---|
| **H.264** | Works over SRT and RTMP | |
| **AV1** | Works on NVENC over Enhanced RTMP, in the next version | A test with YouTube, a long test, and SRT once the mapping to MPEG-TS is final |
| **H.265** | Works on NVENC, over SRT and, in the next version, Enhanced RTMP | A long test |

**Patents, to check with a lawyer before selling or distributing a product.** All three have patent holders or pools that claim fees, AV1 included, although its creators offer it royalty-free. The license of this project covers its code, not those patents, and neither does using an NVIDIA card. Notes from December 2026, not legal advice.

## Ideas under discussion

Not commitments: nothing here is decided, and none of it holds back a release.

### Freeze on input loss

Today the engine defaults to the slate. Programs can opt into a [configurable freeze](contingency.md#freeze-and-recovery) with frame-based recovery. In professional productions someone is watching and ready to act, so that choice could belong to them.

A proposed new default would hold the last frame, go back to live by itself, and report two [events](#after-the-pilot-an-event-api): one when the input is lost and one when it returns. The destinations stay connected all the time. **Everything here is configurable, per program.** The defaults are only a starting point:

| | Default | Can be changed to |
|---|---|---|
| **Input lost** | Freeze the last frame | Cut to the slate by itself |
| **Input returns** | Live by itself | Wait for the operator to confirm |
| **Slate**, such as "we will be right back" | None prepared | Prepared by the user, and turned on by the operator or by itself |
| **Input returns while the slate is on** | The slate leaves the way it came: by itself if it entered by itself, by the operator if the operator turned it on | Always by itself, or always by the operator |

Both events are always reported, and the user decides whether to use them. The sound of an alarm belongs to whoever reads the API, such as a dashboard. The suggested default there is a short sound that stops, or a loop until someone confirms they heard it.

To decide later: the default for what is heard on air during the freeze, also configurable.

### Challenge: freeze on the last clean frame

> [!WARNING]
> Complex, for the far future. It may change a lot of the engine.

When a signal fails physically, such as a bad cable or connector, the last frame often arrives damaged. Holding it on air looks worse than the failure itself. The program would keep a few recent frames in memory and freeze on the last clean one instead of the last one received.

- **Hard part:** knowing which frame is clean. Going back a fixed number of frames is simpler, but the damage may have started earlier. When the damage happens before the sender's encoder, the stream itself is valid and only the picture shows it.
- **Trade-off:** the damaged frame can still be seen for a moment before the loss is confirmed. Never showing it means delaying the program.
- **Two steps:** first go back a fixed number of frames, then find the last clean one automatically. Five frames back is the starting point for the first step: production experience says it avoids many damaged frames, not all. That is 83 ms at 59.94 fps, and about 16 MB of memory in 1080p.
- Configurable, like the rest: the last frame, how many frames back, or the last clean one.

### The API first, the dashboard as a separate program

The encoder is a base for a broadcast ecosystem. What matters is that any software can read its state and send it commands through the [API](api.md), which has to be complete, well documented, and flexible.

Everything an operator can set should be readable and controllable through the API:

| | Through the API today | Missing |
|---|---|---|
| **Input loss** | Force the slate or live, or return to automatic | Change freeze settings while running |
| **Delay** | Video and audio, on air, for the whole program | |
| **Audio mapping** | Any channel to any position of each destination, with its gain, on air | Adding or removing tracks |
| **Outputs** | Start, stop, and reconnect | Add, remove, and edit |
| **Resolution, frame rate, and bitrate** | | All: they are in the program file, read at startup |
| **Monitoring** | State, live updates, per-channel peaks and metrics | Events and picture preview |

**Each destination has its own address, picture quality, and audio mix.** Changing one does not change the others. The delay belongs to the program and is the same for all of its destinations.

Changes would come in two kinds:

- **Real time:** simple and safe on air, applied at once. Examples: freeze, slate, delay, gain, mute, and starting or stopping an output.
- **Prepared, then confirmed:** complex, or able to interrupt the destinations. The user changes several things, reviews them, and applies them all together with one confirmation. Examples: resolution, frame rate, bitrate, audio tracks, and adding or editing outputs.

The audio mapping is kept after a restart. To decide later: how the other changes are saved. An OpenAPI description would help whoever builds on it.

Any dashboard would then be another program that uses this API. People can build their own, or connect the encoder to the software they already have. An **official dashboard**, also a separate program, may come in the far future.

### Scale: from 4 to 8 programs

| | Focus now | The dream |
|---|---|---|
| **Programs in parallel, each isolated** | 4 | 8 |
| **SDI input card** | DeckLink Duo 2, 4 inputs | DeckLink Quad 2, 8 inputs |
| **Audio channels per program** | 8 | 16 |

Sixteen is the goal, not a step to more: it is what broadcast uses, one SDI signal carries 16 embedded channels, and the same number fits SRT. The engine accepts up to 64, but going further is not a goal.

Eight programs already ran together over SRT. Nothing was tested with SDI yet: there is no card, and the DeckLink and the GPU still have to be proven together in the server's virtual machine.

### Challenge: audio routing across all inputs

> [!WARNING]
> Complex, for the far future. It crosses the isolation between programs.
>
> Not a focus, and nothing is built for it now. The only care today is to keep the door open: new audio settings and API fields should leave room to name another input as the source one day.

Today each program mixes only the audio of its own input. In the ideal world, one matrix would see the audio of every video input: 8 inputs with 16 channels each make **128 sources**, and each SRT output takes up to 16 of them, in any direction. Example: channel 7 of video input 4 goes to video output 1.

- **Same pace:** inputs have different clocks and arrive with different delays. They need buffers to line up. The delay is set in each output, for the audio it borrows, so that adjusting one output never moves the source or the other outputs.
- **Isolation:** programs are separate containers so that one never takes down another. If an input fails, only its audio goes silent in the outputs that borrowed it, and an [event](#after-the-pilot-an-event-api) is reported. Those outputs stay on air.
- **Warning to the user:** when the audio comes from another video input, the API says so, for any dashboard to show. Mixing sources can break lip sync, and the audio is lost if that other input fails.

### Challenge: convert any format to any other

> [!WARNING]
> Complex, for the far future.

Ideally the program converts between all formats, in any direction: resolution, frame rate, interlaced or progressive, and SDR or HDR. Examples, all from a 1080i59.94 SDR input:

| Output | What it takes |
|---|---|
| 1080p59.94 SDR | Works today |
| 1080p59.94 HDR | SDR to HDR |
| 4K 59.94 HDR | Scaling and SDR to HDR |
| 4K 29.97 | Scaling and half the frames, which divides evenly |
| 4K 25 | Scaling and a rate that does not divide evenly |
| 4K 24 HDR | All of the above |

| Conversion | Today | Missing |
|---|---|---|
| **1080i to 1080p** | Works: 1080i59.94 becomes 1080p59.94 | |
| **Progressive to 1080i** | | An encoder that supports it, and correct fields |
| **Resolution** | Simple scaling, for each video profile | High-quality scaling to 4K |
| **Frame rate** | Simple: frames are repeated or dropped | Smooth conversion between unrelated rates |
| **SDR and HDR** | SDR only | HLG first, then PQ, then converting between HDR and SDR both ways |

Every broadcast rate and standard should be accepted on both sides:

| Family | Formats |
|---|---|
| **NTSC countries, such as Brazil and the United States** | 59.94, 29.97, and 23.976 fps; 1080i59.94 |
| **PAL countries, such as most of Europe** | 50 and 25 fps; 1080i50 |
| **Whole numbers** | 60, 30, and 24 fps |
| **Standard definition** | NTSC 480i59.94 and PAL 576i50, with their own color (BT.601) and picture shape (4:3 or 16:9) |

Today the program file already accepts all these rates in 720p, 1080, and 2160p, but only 59.94 is tested from end to end. Standard definition is refused.

Inside the NTSC or the PAL family the rates divide evenly, except 23.976. Between families, such as 59.94 to 50, they do not: that is the hard conversion.

Some limits belong to the picture, not to the program:

- 59.94 to 25 or 24 fps does not divide evenly. Dropping frames makes motion uneven, and creating new ones can leave artifacts.
- 1080 to 4K and SDR to HDR do not create detail that was never captured.
- HDR for television is progressive only (BT.2100), so 1080i HDR is not a target.

### Far future: a delay for each destination

Each SRT or RTMP destination of a program could have its own delay. Interesting, but as distant as the full audio matrix above. One delay for the whole program is enough for now.

### Perhaps a decoder, as a parallel project

The focus is encoding. One day a separate project may receive the SRT outputs and decode them, with all their audio channels. This encoder does not depend on it: its outputs stay in open, standard formats, for any receiver.

## Known limitations

- SRT is the qualified input path in the lab. Experimental DeckLink capture requires hardware qualification.
- 1080i input leaves as 1080p59.94 ([why](hardware.md#1080i)).
- An RTMP destination carries one stereo mix. Use SRT for more channels.
- There is no pass-through: the input is always decoded and encoded again.
- A destination that reconnects starts with up to 0.4 s without audio.
- If a sender adds an audio track with a *lower* PID in the middle of a session, the other tracks are renumbered on air. Announce all tracks from the start.
- If a sender sends wrong timestamps for a moment while its clock stays right, sound can be missing for about 6 s. It recovers by itself.
- Picture quality was compared with OBS-like settings, not with a capture from OBS itself.
- OpenH264 comes from Ubuntu, so Cisco's patent license does not cover it. Check the H.264 patent terms before you distribute an image.

## Not planned

Scenes, browser sources, text overlays, transitions, screen capture, and recording. OBS and vMix do that well. This project sits after them.
