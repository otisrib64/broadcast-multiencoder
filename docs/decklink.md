# DeckLink cards

> **Experimental. No card has been tested yet**, only a [simulated one](#simulated-card). The models and connectors below come from Blackmagic's documents, not from our measurements. Do not put it on air before running the [qualification](hardware.md#decklink-qualification).

## Models

| `card` | SDI inputs | Largest picture | Needs a [card mode](#card-mode) | Tested here |
|---|---|---|---|---|
| `duo_2`, `duo_2_mini` | 4 | 1080p60 | Yes, per pair of connectors | No |
| `quad_2` | 8 | 1080p60 | Yes, per pair of connectors | No |
| `8k_pro`, `8k_pro_g2`, `8k_pro_mini` | 4 | 2160p60 | Yes, for the whole card | No |
| `4k_extreme_12g` | 1 | 2160p60 | No | No |
| `studio_4k`, `sdi_4k`, `mini_recorder_4k` | 1 | 2160p30 | No | No |
| `mini_recorder_hd`, `sdi_micro` | 1 | 1080p60 | No | No |

"Largest picture" is what the card captures on one cable, not what the engine has been proven to encode: every measurement so far is up to 1080p59.94. 8K capture is not supported. Only SDI is used, even on cards that also have HDMI.

Sources: [technical specifications](https://www.blackmagicdesign.com/products/decklink/techspecs) and the [SDK manual](https://documents.blackmagicdesign.com/UserManuals/DeckLinkSDKManual.pdf), section 2.4.11. The manual shows one table for the "8K Pro". That the G2 and the Mini follow it is an assumption.

## Choosing the input

```yaml
input:
  type: decklink
  card: duo_2
  connector: 2
  video: { format: 1080p5994, color: bt709-limited }
  audio_map:
    - { track: 0, channel: 0, to: 1 }
    - { track: 0, channel: 1, to: 2 }
```

One program uses one connector. The [embedded audio](audio-matrix.md#embedded-sdi) comes from the same cable.

**The device number is not the connector number.** The SDK counts the odd connectors first:

| Device number | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 |
|---|---|---|---|---|---|---|---|---|
| Duo 2 and 8K Pro | SDI 1 | SDI 3 | SDI 2 | SDI 4 | | | | |
| Quad 2 | SDI 1 | SDI 3 | SDI 5 | SDI 7 | SDI 2 | SDI 4 | SDI 6 | SDI 8 |

`connector` does this conversion, in the order the driver lists the card. **Before the first use, feed a different picture into each connector and check that each program shows the right one.**

`connector` finds the card by its model name, so other Blackmagic models may be in the same machine. With two cards of the same model, or if the driver uses a name we did not expect, use `device_number` instead: `gst-device-monitor-1.0 Video/Source`, from the GStreamer tools, shows it as `device-number`. `card` stays useful there: it still checks the picture format.

`bme-engine plan` shows the place of the connector in the card as `decklink_device`. The log line `sdi_input_opening` shows the model, driver number, persistent ID and audio channel count chosen for each attempt. Confirm the picture and sound before going live.

### Checking the selected source

The driver can list an output-only device between two inputs. If the inputs have numbers 0 and 2, asking for 1 must leave the program on contingency. Use 2 for the second input. Check existing configurations against `gst-device-monitor-1.0` before upgrading, since older builds counted only inputs.

The engine selects the connector in driver order, then opens both sources by the same persistent ID. A unique ID of zero is valid. Negative or duplicate IDs on the selected input stop the attempt. Check the driver and card mode before retrying. A different device number cannot disambiguate a shared persistent ID.

## Card mode

Duo 2, Quad 2 and 8K Pro can join connectors, for example one for input and one for output. Joined connectors are not independent inputs, and some device numbers stop working. For one input per connector the card needs:

| Card | Mode in the SDK | Connectors that change together |
|---|---|---|
| Duo 2, Quad 2 | Two sub-devices, half duplex | 1 and 2, 3 and 4, 5 and 6, 7 and 8 |
| 8K Pro | Four sub-devices, half duplex | All four |

Set it once in Blackmagic Desktop Video Setup. The card remembers it after a restart.

`apply_card_profile: true` makes the engine set it instead. It is off by default because **changing the mode stops whatever is running on the connectors that change together**, including another program or another application. With `device_number`, the engine checks the reported model family against `card` before requesting a profile. If the name is unexpected, set the mode manually and leave `apply_card_profile` off. The engine asks for the mode every time it opens the input, also after an error. Asking for a mode that is already active should change nothing, but that has not been tested.

## When something goes wrong

The program goes to its [contingency](contingency.md) in every case below.

| What happens | What the engine does |
|---|---|
| No signal, or the cable comes out | Reports `lost` and waits. The picture returns with its sound when the signal does |
| Another format arrives, or HDR | Keeps it off air. The health is `degraded` and says what arrived |
| The card stops delivering pictures, even while sending warnings | Reports `lost` after 500 ms without pictures, including after a format mismatch. Ends the session after 3 s and retries 2 s later |
| Another program is using the input | Says so in the log and keeps trying |
| Card or driver missing when the engine starts | Says so in the log. **Restart the engine after fixing it**: GStreamer looks for cards only once |
| The card reports 2 or 8 audio channels | Opens that many. Mapped channels above the limit stay silent |

## Simulated card

[`tests/decklink`](../tests/decklink) has a stand-in for Blackmagic's driver. The real engine and the real GStreamer plugin capture from it, without a card:

```bash
tests/decklink/build.sh /tmp/fake-decklink
BME_ENGINE=target/release/bme-engine tests/decklink/run.py --driver /tmp/fake-decklink --jobs 3
```

The scenarios check the picture of the right connector, 16 audio channels, sound against picture, interlaced motion, signal cuts, wrong formats, a busy input and a capture that stops. The stand-in follows the SDK manual. It cannot show how a real card, its driver or its firmware behaves, nor how much the machine can take.

## How others do it

Read in the source code of each program in December 2026:

| | OBS | FFmpeg | CasparCG | MLT | This engine |
|---|---|---|---|---|---|
| Finds the input by | Permanent ID | Name or ID | Number or permanent ID | Number | Model and connector, then permanent ID |
| Another format arrives | Follows it | Keeps the first | Follows it | Follows it | Stays off air and says why |
| No signal | No special handling found | Bars, last picture or as it comes | Can freeze | Skips the picture | Freeze or slate, as configured |
| Reopens a capture that stopped | Not found | Not found | Not found | Not checked | Yes, after 3 s |

## What the machine needs

- The Blackmagic Desktop Video driver on the host. It is proprietary and is not in the image.
- Access to the card's devices and to the driver's library from inside the container.

## AJA and Matrox

Not supported.

- **AJA**: GStreamer has a plugin, but Ubuntu does not ship it. It would mean building and maintaining the plugin, AJA's library and AJA's driver.
- **Matrox**: no GStreamer plugin was found.
