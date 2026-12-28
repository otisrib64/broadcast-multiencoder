//! SDI capture from Blackmagic DeckLink cards. Experimental: never run with a physical card.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use bme_core::decklink::IndependentInputs;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

use super::Ingest;
use crate::program::lock;
use crate::settings::DecklinkInput;

impl Ingest {
    pub(super) fn build_decklink(self: &Arc<Self>, input: DecklinkInput) -> Result<gst::Pipeline> {
        let pipeline = gst::Pipeline::with_name("decklink");
        self.clock.attach(&pipeline);
        let canvas = self.feed.video_caps().context("program canvas caps")?;
        let (video, audio) = decklink_sources(input, self.deinterlace)?;
        video
            .by_name("canvas")
            .context("DeckLink canvas")?
            .set_property("caps", &canvas);
        let source = video.by_name("capture").context("DeckLink input")?;
        let feed = self.feed.clone();
        let expected = self.expected.clone();
        let monitor = self.monitor.clone();
        let recovery = feed.clone();
        let compatible = AtomicBool::new(false);
        source
            .static_pad("src")
            .context("DeckLink video output")?
            .add_probe(
                gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER,
                move |_, info| {
                    if let Some(gst::EventView::Caps(event)) = info.event().map(|e| e.view()) {
                        let matches = matches_format(event.caps(), &expected);
                        compatible.store(matches, Ordering::Relaxed);
                        *lock(&monitor.format_error) = (!matches)
                            .then(|| format!("expected {expected}, received {}", event.caps()));
                        if !matches {
                            recovery.reset_recovery();
                        }
                    }
                    if !compatible.load(Ordering::Relaxed) && info.buffer().is_some() {
                        return gst::PadProbeReturn::Drop;
                    }
                    gst::PadProbeReturn::Ok
                },
            );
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
}

fn matches_format(caps: &gst::CapsRef, expected: &bme_core::VideoFormat) -> bool {
    let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
        return false;
    };
    let rate = expected.frame_rate;
    info.width() == expected.resolution.width
        && info.height() == expected.resolution.height
        && info.is_interlaced() == expected.interlaced
        && info.fps() == gst::Fraction::new(rate.num as i32, rate.den as i32)
}

fn decklink_sources(input: DecklinkInput, deinterlace: bool) -> Result<(gst::Bin, gst::Bin)> {
    let device = input.device;
    let profile = match input.mode {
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
        "decklinkvideosrc name=capture device-number={device} profile={profile} connection=sdi mode=auto drop-no-signal-frames=true \
         ! queue ! {fields} videoconvert ! capsfilter name=canvas ! appsink name=out sync=false async=false"
    ), false)?;
    let audio = gst::parse::bin_from_description(&format!(
        "decklinkaudiosrc device-number={device} connection=embedded channels=16 \
         ! queue ! audioconvert ! audio/x-raw,channels=16,format=F32LE,rate=48000,layout=interleaved,channel-mask=(bitmask)0x0 \
         ! appsink name=out sync=false async=false"
    ), false)?;
    Ok((video, audio))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_different_capture_rate_before_conversion() {
        gst::init().unwrap();
        let expected: bme_core::VideoFormat = "1080p5994".parse().unwrap();
        for (num, den, ok) in [(60000, 1001, true), (60, 1, false)] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "UYVY")
                .field("width", 1920i32)
                .field("height", 1080i32)
                .field("framerate", gst::Fraction::new(num, den))
                .build();
            assert_eq!(matches_format(&caps, &expected), ok);
        }
    }

    #[test]
    #[ignore = "requires the GStreamer DeckLink plugin"]
    fn builds_decklink_capture_branches() {
        gst::init().unwrap();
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
                let input = DecklinkInput { device: 2, mode };
                let (video, audio) = decklink_sources(input, deinterlace).unwrap();
                let capture = video.by_name("capture").unwrap();
                assert!(capture.property::<bool>("drop-no-signal-frames"));
                assert_eq!(capture.property::<i32>("device-number"), 2);
                let chosen = capture.property_value("profile");
                let (_, chosen) = gst::glib::EnumValue::from_value(&chosen).unwrap();
                assert_eq!(chosen.nick(), profile);
                assert!(capture.has_property("signal"));
                assert!(audio.by_name("out").is_some());
            }
        }
    }
}
