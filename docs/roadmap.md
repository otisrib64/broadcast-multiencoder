# Roadmap and limitations

## Status

Version 0.2 is in development. The engine runs end to end and has survived 8 h of injected failures on a GPU. **It has not been on air yet.** Try it in parallel with what you use today, not instead of it.

## Next

| | Step | Done when |
|---|---|---|
| 1 | **27 h soak** on a GPU, with failures | Nothing grows and nothing drops |
| 2 | **Off-air pilot** next to a production encoder, with a real SRT receiver | Several full events without intervention |
| 3 | **Web panel** and **Companion module** | An operator runs a program without calling the API by hand |

`v1.0.0` comes after step 2.

Later, without a date: SDI input with Blackmagic DeckLink (no card to test with yet), several GPUs and network cards, NDI, OMT, ST 2110, Enhanced RTMP, HDR, 4K, and 4:2:2 ([the big goals](../README.md#where-we-want-to-get)). Some of these names already parse in the configuration; the engine refuses them with a clear message.

## Known limitations

- SRT is the only input.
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
