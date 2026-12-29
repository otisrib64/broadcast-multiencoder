//! SDI capture from Blackmagic DeckLink cards. Experimental: proven only against a simulated card.

use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use bme_core::decklink::IndependentInputs;
use bme_core::VideoFormat;
use bme_service::{log_event, Level};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;
use serde_json::json;

use super::Ingest;
use crate::program::lock;
use crate::settings::{DecklinkDevice, DecklinkInput};

/// A card delivers a picture per frame even with no cable, so silence means a stopped capture.
pub(super) const STOPPED_CAPTURE_MS: i64 = 3_000;

/// One input as the driver lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedInput {
    number: u32,
    model: String,
    persistent_id: i64,
    max_channels: u32,
}

impl Ingest {
    pub(super) fn build_decklink(self: &Arc<Self>, input: DecklinkInput) -> Result<gst::Pipeline> {
        let listed = listed_inputs()?;
        let chosen = choose_input(&listed, input.device)?;
        log_event(
            Level::Info,
            "sdi_input_opening",
            json!({
                "model": chosen.model,
                "device_number": chosen.number,
                "persistent_id": chosen.persistent_id,
                "channels": chosen.channels(),
            }),
        );
        let pipeline = gst::Pipeline::with_name("decklink");
        self.clock.attach(&pipeline);
        let canvas = self.feed.video_caps().context("program canvas caps")?;
        let (video, audio) = decklink_sources(chosen, input.mode, self.deinterlace)?;
        video
            .by_name("canvas")
            .context("DeckLink canvas")?
            .set_property("caps", &canvas);
        let source = video.by_name("capture").context("DeckLink input")?;
        self.filter_pictures(&source)?;
        let feed = self.feed.clone();
        source.connect_notify(Some("signal"), move |source, _| {
            if !source.property::<bool>("signal") {
                feed.reset_recovery();
            }
        });
        pipeline.add_many([&video, &audio])?;
        self.receive_video(&video)?;
        self.receive_audio(&audio, || Some(0))?;
        Ok(pipeline)
    }

    /// Lets through only pictures of a real signal in the configured format.
    fn filter_pictures(&self, source: &gst::Element) -> Result<()> {
        let feed = self.feed.clone();
        let expected = self.expected.clone();
        let monitor = self.monitor.clone();
        let mut problem = None;
        let filter = move |info: &gst::PadProbeInfo| {
            if let Some(gst::EventView::Caps(event)) = info.event().map(|e| e.view()) {
                problem = format_problem(event.caps(), &expected);
                if problem.is_some() {
                    feed.reset_recovery();
                }
            }
            let Some(picture) = info.buffer() else {
                return gst::PadProbeReturn::Ok;
            };
            monitor.mark(&monitor.last_bytes_ms);
            // Without a signal the card invents both the picture and its format.
            let has_signal = !picture.flags().contains(gst::BufferFlags::GAP);
            *lock(&monitor.format_error) = problem.clone().filter(|_| has_signal);
            if has_signal && problem.is_none() {
                gst::PadProbeReturn::Ok
            } else {
                gst::PadProbeReturn::Drop
            }
        };
        let filter = Mutex::new(filter);
        source
            .static_pad("src")
            .context("DeckLink video output")?
            .add_probe(
                gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER,
                move |_, info| (lock(&filter))(info),
            );
        Ok(())
    }
}

/// What the driver lists, in its own order. GStreamer reads it once per process.
fn listed_inputs() -> Result<Vec<ListedInput>> {
    let provider = gst::DeviceProviderFactory::by_name("decklinkdeviceprovider")
        .context("the GStreamer DeckLink plugin is missing")?;
    let mut inputs = provider
        .devices()
        .into_iter()
        .filter(|device| device.has_classes("Video/Source"))
        .map(|device| {
            let props = device.properties().context("missing DeckLink properties")?;
            Ok(ListedInput {
                number: props.get("device-number")?,
                model: props.get("model-name").unwrap_or_default(),
                // GStreamer omits the property for ID zero.
                persistent_id: props.get_optional("persistent-id")?.unwrap_or(0),
                max_channels: props.get("max-channels")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    inputs.sort_by_key(|input| input.number);
    Ok(inputs)
}

impl ListedInput {
    fn channels(&self) -> u32 {
        match self.max_channels {
            16.. => 16,
            8.. => 8,
            _ => 2,
        }
    }
}

fn choose_input(listed: &[ListedInput], device: DecklinkDevice) -> Result<&ListedInput> {
    if listed.is_empty() {
        bail!("no DeckLink found: check the card and Blackmagic's driver, then restart the engine");
    }
    let chosen = resolve_device(listed, device)?;
    let id = chosen.persistent_id;
    let number = chosen.number;
    let matching_ids = listed.iter().filter(|input| input.persistent_id == id);
    if id < 0 || matching_ids.count() != 1 {
        bail!("invalid or ambiguous DeckLink persistent ID {id} for device {number}");
    }
    if listed.iter().filter(|input| input.number == number).count() != 1 {
        bail!("duplicate DeckLink device number {number}");
    }
    if chosen.max_channels < 2 {
        bail!(
            "DeckLink device {} reports fewer than two audio channels",
            chosen.number
        );
    }
    Ok(chosen)
}

fn resolve_device(listed: &[ListedInput], device: DecklinkDevice) -> Result<&ListedInput> {
    let models = || {
        listed
            .iter()
            .map(|input| format!("{}: {}", input.number, input.model))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match device {
        DecklinkDevice::Number {
            number,
            profile_card,
        } => {
            let input = listed
                .iter()
                .find(|input| input.number == u32::from(number))
                .with_context(|| {
                    format!(
                        "no DeckLink device {number}; available inputs: {}",
                        models()
                    )
                })?;
            if let Some(card) = profile_card {
                if !input.model.starts_with(card.model_family()) {
                    bail!(
                        "refusing to apply {} profile to device {number} ({})",
                        card.model_family(),
                        input.model
                    );
                }
            }
            Ok(input)
        }
        DecklinkDevice::Connector { card, connector } => {
            let of_card: Vec<_> = listed
                .iter()
                .filter(|input| input.model.starts_with(card.model_family()))
                .collect();
            if of_card.len() != card.input_count() {
                bail!(
                    "expected one {} with {} inputs; available inputs: {}. Use device_number",
                    card.model_family(),
                    card.input_count(),
                    models()
                );
            }
            card.device_number(connector)
                .and_then(|index| of_card.get(usize::from(index)).copied())
                .with_context(|| format!("{} has no SDI {connector}", card.model_family()))
        }
    }
}

/// Why the arriving pictures cannot go on air.
fn format_problem(caps: &gst::CapsRef, expected: &VideoFormat) -> Option<String> {
    let mismatch = || format!("expected {expected}, received {caps}");
    let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
        return Some(mismatch());
    };
    let rate = expected.frame_rate;
    let is_expected = info.width() == expected.resolution.width
        && info.height() == expected.resolution.height
        && info.is_interlaced() == expected.interlaced
        && info.fps() == gst::Fraction::new(rate.num as i32, rate.den as i32);
    if !is_expected {
        return Some(mismatch());
    }
    let is_hdr = matches!(
        info.colorimetry().transfer(),
        gst_video::VideoTransferFunction::Smpte2084 | gst_video::VideoTransferFunction::AribStdB67
    );
    is_hdr.then(|| format!("HDR input is not supported, received {caps}"))
}

fn decklink_sources(
    input: &ListedInput,
    mode: Option<IndependentInputs>,
    deinterlace: bool,
) -> Result<(gst::Bin, gst::Bin)> {
    let id = input.persistent_id;
    let channels = input.channels();
    let profile = match mode {
        None => "default",
        Some(IndependentInputs::TwoSubDevicesHalf) => "two-sub-devices-half",
        Some(IndependentInputs::FourSubDevicesHalf) => "four-sub-devices-half",
    };
    // `deinterlace` refuses 10-bit SDI (v210), and the program is 8-bit anyway.
    let fields = if deinterlace {
        "videoconvert ! video/x-raw,format=UYVY ! deinterlace fields=all !"
    } else {
        ""
    };
    let video = gst::parse::bin_from_description(&format!(
        "decklinkvideosrc name=capture persistent-id={id} profile={profile} connection=sdi mode=auto \
         ! queue ! {fields} videoconvert ! capsfilter name=canvas ! appsink name=out sync=false async=false"
    ), false)?;
    // By default the source hides up to 40 ms of drift, and keeps the old times for a second after
    // a gap. The program's own servo has to see both.
    let audio = gst::parse::bin_from_description(&format!(
        "decklinkaudiosrc name=sound persistent-id={id} connection=embedded channels={channels} \
         alignment-threshold=1000000 discont-wait=0 \
         ! queue ! audioconvert ! audio/x-raw,channels={channels},format=F32LE,rate=48000,layout=interleaved,channel-mask=(bitmask)0x0 \
         ! appsink name=out sync=false async=false"
    ), false)?;
    Ok((video, audio))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bme_core::decklink::DecklinkCard;

    fn listed(models: &[&str]) -> Vec<ListedInput> {
        models
            .iter()
            .zip(0..)
            .map(|(model, number)| ListedInput {
                number,
                model: (*model).into(),
                persistent_id: 100 + i64::from(number),
                max_channels: 16,
            })
            .collect()
    }

    fn numbered(number: u16) -> DecklinkDevice {
        DecklinkDevice::Number {
            number,
            profile_card: None,
        }
    }

    #[test]
    fn preserves_gaps_and_zero_id_in_driver_numbering() {
        let mut inputs = listed(&["DeckLink Duo 2"; 3]);
        inputs.remove(1);
        inputs[1].persistent_id = 0;
        assert!(choose_input(&inputs, numbered(1)).is_err());
        assert_eq!(choose_input(&inputs, numbered(2)).unwrap().persistent_id, 0);
    }

    #[test]
    fn refuses_ambiguous_or_invalid_identifiers() {
        for (number, id) in [(1, 100), (1, -1), (0, 101)] {
            let mut inputs = listed(&["DeckLink Duo 2"; 2]);
            inputs[1].number = u32::from(number);
            inputs[1].persistent_id = id;
            assert!(choose_input(&inputs, numbered(number)).is_err());
        }
    }

    #[test]
    fn checks_the_model_before_applying_a_profile_by_number() {
        let inputs = listed(&["DeckLink Duo 2"]);
        for (card, ok) in [(DecklinkCard::Duo2, true), (DecklinkCard::EightKPro, false)] {
            let device = DecklinkDevice::Number {
                number: 0,
                profile_card: Some(card),
            };
            assert_eq!(choose_input(&inputs, device).is_ok(), ok);
        }
    }

    #[test]
    fn limits_capture_to_supported_channel_counts() {
        let mut inputs = listed(&["DeckLink Duo 2"]);
        for (max, expected) in [(0, None), (2, Some(2)), (8, Some(8)), (32, Some(16))] {
            inputs[0].max_channels = max;
            let actual = choose_input(&inputs, numbered(0))
                .ok()
                .map(ListedInput::channels);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn rejects_other_formats_and_hdr_before_conversion() {
        gst::init().unwrap();
        let expected: VideoFormat = "1080p5994".parse().unwrap();
        let cases = [
            (60000, 1001, "bt709", true),
            (60, 1, "bt709", false),
            (60000, 1001, "bt2100-pq", false),
            (60000, 1001, "bt2100-hlg", false),
        ];
        for (num, den, colorimetry, ok) in cases {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "UYVY")
                .field("width", 1920i32)
                .field("height", 1080i32)
                .field("framerate", gst::Fraction::new(num, den))
                .field("colorimetry", colorimetry)
                .build();
            let problem = format_problem(&caps, &expected);
            assert_eq!(problem.is_none(), ok, "{num}/{den} {colorimetry}");
        }
    }

    #[test]
    fn finds_the_input_in_the_order_of_the_driver() {
        let duo = ["DeckLink Duo 2"; 4];
        let mixed = [&["DeckLink SDI 4K"][..], &duo].concat();
        let sdi = |connector| DecklinkDevice::Connector {
            card: DecklinkCard::Duo2,
            connector,
        };
        let cases = [
            (&duo[..], sdi(2), Some(102)),
            (&mixed, sdi(2), Some(103)),
            (&mixed, numbered(0), Some(100)),
            (&mixed, numbered(5), None),
            (&duo[..2], sdi(1), None),
            (&[], sdi(1), None),
        ];
        for (models, device, expected) in cases {
            let inputs = listed(models);
            let found = choose_input(&inputs, device).ok();
            assert_eq!(
                found.map(|input| input.persistent_id),
                expected,
                "{device:?}"
            );
        }
    }

    #[test]
    #[ignore = "requires the GStreamer DeckLink plugin"]
    fn builds_decklink_capture_branches() {
        gst::init().unwrap();
        let input = &listed(&["DeckLink Duo 2"])[0];
        let modes = [
            (None, "default"),
            (
                Some(IndependentInputs::TwoSubDevicesHalf),
                "two-sub-devices-half",
            ),
            (
                Some(IndependentInputs::FourSubDevicesHalf),
                "four-sub-devices-half",
            ),
        ];
        for (mode, profile) in modes {
            for deinterlace in [false, true] {
                let (video, audio) = decklink_sources(input, mode, deinterlace).unwrap();
                let capture = video.by_name("capture").unwrap();
                let sound = audio.by_name("sound").unwrap();
                assert_eq!(capture.property::<i64>("persistent-id"), 100);
                assert_eq!(sound.property::<i64>("persistent-id"), 100);
                let chosen = capture.property_value("profile");
                let (_, chosen) = gst::glib::EnumValue::from_value(&chosen).unwrap();
                assert_eq!(chosen.nick(), profile);
                assert!(capture.has_property("signal"));
            }
        }
    }
}
