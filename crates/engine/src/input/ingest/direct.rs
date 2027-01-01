//! Take decoded pictures that already are what the program wants straight from the decoder.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

use super::PictureReceiver;
use crate::program::card::{is_on_card, Deinterlacer, Fields};
use crate::program::pipeline::lock;

/// How pictures of one format get to the program.
enum Route {
    /// As they are.
    Direct,
    /// Split into fields on the card.
    Fields(Deinterlacer, Fields),
    /// Through the elements after the decoder.
    Conversion,
}

/// Hands each picture that needs no conversion to `receive` and keeps it from the elements
/// after `decoder`, which convert all others. Checked again whenever the format changes.
pub(super) fn bypass_conversion(
    decoder: &gst::Element,
    canvas: &gst::Caps,
    receive: Arc<PictureReceiver>,
) -> Result<()> {
    let canvas = gst_video::VideoInfo::from_caps(canvas).context("canvas layout")?;
    let checked = Mutex::new(None::<(gst::Caps, Route)>);
    let pad = decoder.static_pad("src").context("decoder source pad")?;
    let (feed, wanted) = (receive.ingest.feed.clone(), canvas.clone());
    pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM, move |_, info| {
        let Some(query) = info.query_mut() else {
            return gst::PadProbeReturn::Ok;
        };
        let is_ready = match query.view() {
            gst::QueryView::Allocation(wish) => {
                wish.get().0.is_some_and(|caps| is_canvas(caps, &wanted))
            }
            _ => false,
        };
        if is_ready && feed.offer_buffers(query) {
            return gst::PadProbeReturn::Handled;
        }
        gst::PadProbeReturn::Ok
    });
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let (Some(caps), Some(buffer)) = (pad.current_caps(), info.buffer()) else {
            return gst::PadProbeReturn::Ok;
        };
        let mut checked = lock(&checked);
        let route = match &*checked {
            Some((known, _)) if *known == caps => checked.as_ref(),
            _ => {
                let route = choose_route(&caps, &canvas, &receive);
                *checked = Some((caps.clone(), route));
                checked.as_ref()
            }
        };
        let segment = pad.sticky_event::<gst::event::Segment>(0);
        let (Some((_, route)), Some(segment)) = (route, segment) else {
            return gst::PadProbeReturn::Ok;
        };
        let hand_over = |buffer: &gst::Buffer, caps: &gst::Caps| {
            let sample = gst::Sample::builder()
                .buffer(buffer)
                .caps(caps)
                .segment(segment.segment())
                .build();
            receive.take(&sample);
        };
        match route {
            Route::Direct => hand_over(buffer, &caps),
            Route::Fields(deinterlacer, fields) => match deinterlacer.split(buffer, fields) {
                Some(Ok(pictures)) => {
                    for picture in &pictures {
                        hand_over(picture, &fields.caps);
                    }
                }
                Some(Err(err)) => {
                    gst::warning!(gst::CAT_DEFAULT, "Deinterlacing off the card: {err:#}");
                    *checked = Some((caps, Route::Conversion));
                    return gst::PadProbeReturn::Ok;
                }
                None => return gst::PadProbeReturn::Ok,
            },
            Route::Conversion => return gst::PadProbeReturn::Ok,
        }
        gst::PadProbeReturn::Drop
    });
    Ok(())
}

fn choose_route(
    caps: &gst::Caps,
    canvas: &gst_video::VideoInfo,
    receiver: &PictureReceiver,
) -> Route {
    if !is_canvas(caps, canvas) {
        return Route::Conversion;
    }
    let is_interlaced = gst_video::VideoInfo::from_caps(caps).is_ok_and(|i| i.is_interlaced());
    if !is_interlaced || !receiver.ingest.deinterlace {
        return Route::Direct;
    }
    let feed = &receiver.ingest.feed;
    let deinterlacer = feed.card.as_ref().and_then(|card| card.deinterlacer());
    let prepared = deinterlacer.and_then(|deinterlacer| {
        let fields = deinterlacer.prepare(caps, |query| feed.offer_buffers(query));
        Some((deinterlacer, fields.ok()?))
    });
    prepared.map_or(Route::Conversion, |(d, fields)| Route::Fields(d, fields))
}

/// True if conversion would leave every sample as it is. The converter touches them only for
/// another matrix or for full range. Many senders leave range, transfer and primaries
/// undeclared, which the canvas then names without a change to the picture.
fn is_canvas(caps: &gst::CapsRef, canvas: &gst_video::VideoInfo) -> bool {
    let info = gst_video::VideoInfo::from_caps(caps);
    is_on_card(caps)
        && info.is_ok_and(|info| {
            info.format() == canvas.format()
                && (info.width(), info.height()) == (canvas.width(), canvas.height())
                && info.par() == canvas.par()
                && info.colorimetry().matrix() == canvas.colorimetry().matrix()
                && info.colorimetry().range() != gst_video::VideoColorRange::Range0_255
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::card::on_card;

    fn caps(width: i32, colorimetry: Option<&str>) -> gst::Caps {
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .field("width", width)
            .field("height", 1080i32)
            .field("framerate", gst::Fraction::new(60000, 1001));
        caps.field_if_some("colorimetry", colorimetry).build()
    }

    #[test]
    fn converts_whatever_differs_from_the_canvas() {
        gst::init().unwrap();
        let canvas = gst_video::VideoInfo::from_caps(&caps(1920, Some("bt709"))).unwrap();
        let is_ready = |caps: &gst::Caps| is_canvas(&on_card(caps), &canvas);
        assert!(is_ready(&caps(1920, Some("bt709"))));
        assert!(is_ready(&caps(1920, None)), "the default of this size");
        assert!(!is_ready(&caps(1440, Some("bt709"))));
        assert!(!is_ready(&caps(1920, Some("bt601"))));
        assert!(!is_ready(&caps(1920, Some("1:3:5:1"))), "full range");
        assert!(
            !is_canvas(&caps(1920, Some("bt709")), &canvas),
            "main memory"
        );
        let mut anamorphic = caps(1920, Some("bt709"));
        anamorphic
            .make_mut()
            .set("pixel-aspect-ratio", gst::Fraction::new(4, 3));
        assert!(!is_ready(&anamorphic));
    }

    /// What the conversion branch makes of one picture of noise.
    fn convert(picture: &[u8], from: &gst::Caps, canvas: &gst::Caps) -> Vec<u8> {
        let branch = gst::parse::bin_from_description(
            "videoconvert name=convert ! videoscale ! capsfilter name=canvas \
             ! videobalance name=range ! appsink name=out sync=false",
            true,
        )
        .unwrap();
        super::super::color::normalize_color(&branch, canvas.clone()).unwrap();
        let source = gstreamer_app::AppSrc::builder().caps(from).build();
        source.set_format(gst::Format::Time);
        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([source.upcast_ref(), branch.upcast_ref::<gst::Element>()])
            .unwrap();
        source.link(&branch).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let mut buffer = gst::Buffer::from_slice(picture.to_vec());
        buffer.get_mut().unwrap().set_pts(gst::ClockTime::ZERO);
        source.push_buffer(buffer).unwrap();
        let sink = branch.by_name("out").unwrap();
        let sink = sink.downcast::<gstreamer_app::AppSink>().unwrap();
        let sample = sink.pull_sample().unwrap();
        pipeline.set_state(gst::State::Null).unwrap();
        let bytes = sample.buffer().unwrap().map_readable().unwrap().to_vec();
        bytes
    }

    #[test]
    fn skips_only_conversions_that_change_no_byte() {
        gst::init().unwrap();
        let canvas = caps(1920, Some("bt709"));
        let info = gst_video::VideoInfo::from_caps(&canvas).unwrap();
        let noise = |n: u32| (n.wrapping_mul(2_654_435_761) >> 24) as u8;
        let picture: Vec<u8> = (0..info.size() as u32).map(noise).collect();
        // range:matrix:transfer:primaries, zero being undeclared. Transfer 16 is BT.601.
        for range in [0, 2] {
            for transfer in [0, 1, 4, 5, 7, 16] {
                for primaries in [0, 1, 2, 3, 4, 7] {
                    for site in [None, Some("mpeg2"), Some("jpeg")] {
                        let color = format!("{range}:3:{transfer}:{primaries}");
                        let mut input = caps(1920, Some(&color));
                        if let Some(site) = site {
                            input.make_mut().set("chroma-site", site);
                        }
                        assert!(is_canvas(&on_card(&input), &info), "{input}");
                        let converted = convert(&picture, &input, &canvas);
                        assert!(converted == picture, "{input}");
                    }
                }
            }
        }
    }
}
