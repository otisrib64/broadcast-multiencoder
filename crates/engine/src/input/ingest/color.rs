//! Convert decoded SRT pictures to the program's color matrix and range.
//! The converter sees the input format before the canvas filter fixes the output.

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

/// Brings decoded SRT video to BT.709 limited range, which is what every encoder is told it gets.
///
/// `videoconvert` translates the matrix, but GStreamer 1.28 relabels full range as limited without
/// touching a pixel. So the range stays as it came, and `videobalance` scales it afterwards.
pub(super) fn normalize_color(branch: &gst::Bin, canvas: gst::Caps) -> Result<()> {
    let element = |name: &str| branch.by_name(name).with_context(|| format!("find {name}"));
    let (canvas_filter, range) = (element("canvas")?, element("range")?);
    let input = element("convert")?
        .static_pad("sink")
        .context("converter sink pad")?;
    let apply = move |is_full_range: bool| {
        // GStreamer colorimetry "range:matrix:transfer:primaries": 1:3:5:1 is full-range BT.709.
        let colorimetry = if is_full_range { "1:3:5:1" } else { "bt709" };
        let mut caps = canvas.clone();
        caps.make_mut().set("colorimetry", colorimetry);
        canvas_filter.set_property("caps", caps);
        let (contrast, brightness, saturation) = if is_full_range {
            // The element computes 16 + (Y - 16) * contrast + 255 * brightness.
            let contrast = 219.0 / 255.0;
            (contrast, 16.0 * contrast / 255.0, 224.0 / 255.0)
        } else {
            (1.0, 0.0, 1.0)
        };
        range.set_property("contrast", contrast);
        range.set_property("brightness", brightness);
        range.set_property("saturation", saturation);
    };
    apply(false);
    input.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::EventView::Caps(event)) = info.event().map(|event| event.view()) {
            if let Ok(video) = gst_video::VideoInfo::from_caps(event.caps()) {
                apply(video.colorimetry().range() == gst_video::VideoColorRange::Range0_255);
            }
        }
        gst::PadProbeReturn::Ok
    });
    Ok(())
}
