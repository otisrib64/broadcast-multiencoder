# DeckLink cards

> **Experimental. No card has been tested yet.** The models and connectors below come from Blackmagic's documents, not from our measurements. Do not put it on air before running the [qualification](hardware.md#decklink-qualification).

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

`connector` does this conversion. GStreamer sorts the devices by their permanent ID, which should give the same order but is not guaranteed. **Before the first use, feed a different picture into each connector and check that each program shows the right one.**

With more than one Blackmagic device in the machine, use `device_number` instead of `connector`. `gst-device-monitor-1.0 Video/Source`, from the GStreamer tools, lists them. `card` stays useful there: it still checks the picture format.

`bme-engine plan` shows the resulting number as `decklink_device`.

## Card mode

Duo 2, Quad 2 and 8K Pro can join connectors, for example one for input and one for output. Joined connectors are not independent inputs, and some device numbers stop working. For one input per connector the card needs:

| Card | Mode in the SDK | Connectors that change together |
|---|---|---|
| Duo 2, Quad 2 | Two sub-devices, half duplex | 1 and 2, 3 and 4, 5 and 6, 7 and 8 |
| 8K Pro | Four sub-devices, half duplex | All four |

Set it once in Blackmagic Desktop Video Setup. The card remembers it after a restart.

`apply_card_profile: true` makes the engine set it instead. It is off by default because **changing the mode stops whatever is running on the connectors that change together**, including another program or another application. The engine asks for the mode every time it opens the input, also after an error. Asking for a mode that is already active should change nothing, but that has not been tested.

## What the machine needs

- The Blackmagic Desktop Video driver on the host. It is proprietary and is not in the image.
- Access to the card's devices and to the driver's library from inside the container.

## AJA and Matrox

Not supported.

- **AJA**: GStreamer has a plugin, but Ubuntu does not ship it. It would mean building and maintaining the plugin, AJA's library and AJA's driver.
- **Matrox**: no GStreamer plugin was found.
