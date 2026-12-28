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
            json!({ "model": chosen.model, "persistent_id": chosen.persistent_id }),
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
    let mut found: Vec<gst::Structure> = provider
        .devices()
        .into_iter()
        .filter(|device| device.has_classes("Video/Source"))
        .filter_map(|device| device.properties())
        .collect();
    // The plugin sorts its list by ID, but the connectors follow the order of the driver.
    found.sort_by_key(|input| input.get::<u32>("device-number").unwrap_or(u32::MAX));
    Ok(found
        .iter()
        .map(|found| ListedInput {
            model: found.get("model-name").unwrap_or_default(),
            // Left out when the driver gives none; the plugin then looks for 0.
            persistent_id: found.get("persistent-id").unwrap_or(0),
            max_channels: found.get("max-channels").unwrap_or(2),
        })
        .collect())
}

/// Finds the input by what the driver lists: the plugin's own numbers follow another order.
fn choose_input(listed: &[ListedInput], device: DecklinkDevice) -> Result<&ListedInput> {
    if listed.is_empty() {
        bail!("no DeckLink found: check the card and Blackmagic's driver, then restart the engine");
    }
    let models = || {
        let names: Vec<&str> = listed.iter().map(|input| input.model.as_str()).collect();
        names.join(", ")
    };
    match device {
        DecklinkDevice::Number(number) => listed.get(usize::from(number)).with_context(|| {
            format!(
                "no DeckLink device {number}; the driver lists, from 0: {}",
                models()
            )
        }),
        DecklinkDevice::Connector { card, connector } => {
            let of_card: Vec<&ListedInput> = listed
                .iter()
                .filter(|input| input.model.starts_with(card.model_family()))
                .collect();
            let index = card.device_number(connector).map(usize::from);
            if of_card.len() != card.input_count() {
                bail!(
                    "expected one {} with {} inputs; the driver lists, from 0: {}. Use device_number",
                    card.model_family(),
                    card.input_count(),
                    models()
                );
            }
            index
                .and_then(|index| of_card.get(index).copied())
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
    let channels = if input.max_channels >= 16 { 16 } else { 8 };
    let profile = match mode {
        None => "default",
        Some(IndependentInputs::TwoSubDevicesHalf) => "two-sub-devices-half",
        Some(IndependentInputs::FourSubDevicesHalf) => "four-sub-devices-half",
    };
    let fields = if deinterlace {
        "deinterlace fields=all !"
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
            .zip(100..)
            .map(|(model, persistent_id)| ListedInput {
                model: (*model).into(),
                persistent_id,
                max_channels: 16,
            })
            .collect()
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
            (&mixed, DecklinkDevice::Number(0), Some(100)),
            (&mixed, DecklinkDevice::Number(5), None),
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
