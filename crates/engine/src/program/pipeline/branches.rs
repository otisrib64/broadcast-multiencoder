//! Build the paths from raw pictures and sound to encoded units.
//! The picture switch puts the live picture or the slate on air. The audio bus carries all program channels
//! together before each destination gets its own stereo mix. Caps describe the
//! negotiated media format between linked GStreamer elements.

use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
use bme_core::config::FieldOrder;
use bme_core::{
    ProgramConfig, VideoCodec, VideoProfile, AAC_FRAME_SAMPLES, CANONICAL_AUDIO_SAMPLE_RATE_HZ,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use super::{lock, AccessUnit, StreamKey, TrackChain, TrackSpec, UnitHandler, MAX_RAW_AUDIO_QUEUE};
use crate::program::card::{can_stay_on_card, on_card, takes_canvas, Card};
use crate::program::clock::running_time_ns;
use crate::program::contingency::{AirSwitch, Medium, OnAir};
use crate::program::encoder;
use crate::program::picture_switch::PictureSwitch;
use crate::program::timeline::Stamp;

const SLATE_DECODE_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

/// Describe the common picture size, pixel format and timing before per-profile scaling.
pub(super) fn canvas_caps(cfg: &ProgramConfig, format: &str) -> gst::Caps {
    let resolution = cfg.input.video.format.resolution;
    let rate = cfg.program_frame_rate();
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", format)
        .field("width", resolution.width as i32)
        .field("height", resolution.height as i32)
        .field(
            "framerate",
            gst::Fraction::new(rate.num as i32, rate.den as i32),
        )
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .field("colorimetry", "bt709")
        // Standard broadcast 4:2:0 alignment: chroma co-sited horizontally, centered vertically.
        .field("chroma-site", "mpeg2");
    if !cfg.output_interlaced() {
        return caps.field("interlace-mode", "progressive").build();
    }
    let order = match cfg.input.video.field_order {
        FieldOrder::Tff => "top-field-first",
        FieldOrder::Bff => "bottom-field-first",
    };
    caps.field("interlace-mode", "interleaved")
        .field("field-order", order)
        .build()
}

fn bus_caps(channels: u16) -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32)
        .field("channels", i32::from(channels))
        // Zero prevents GStreamer from assuming a surround layout on the discrete bus.
        .field("channel-mask", gst::Bitmask::new(0))
        .build()
}

/// Two interleaved channels with explicit left and right speaker positions.
pub(super) fn stereo_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32)
        .field("channels", 2i32)
        .field("channel-mask", gst::Bitmask::new(0x3))
        .build()
}

/// Queue raw buffers for a streaming thread. Drop the oldest on overflow.
/// Latency is in nanoseconds and is advertised separately from the queue limit.
pub(super) fn live_source(
    caps: &gst::Caps,
    latency_ns: i64,
    max_time: gst::ClockTime,
) -> gst_app::AppSrc {
    let source = gst_app::AppSrc::builder()
        .caps(caps)
        .format(gst::Format::Time)
        .is_live(true)
        .max_buffers(0)
        .max_bytes(0)
        .max_time(max_time)
        .leaky_type(gst_app::AppLeakyType::Downstream)
        .build();
    // Advertise the wait budget to the downstream live mixer (picture switch or `audiomixer`).
    source.set_latency(
        gst::ClockTime::from_nseconds(latency_ns as u64),
        gst::ClockTime::NONE,
    );
    source
}

fn make(factory: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .with_context(|| format!("create element {factory}"))
}

fn capsfilter(caps: &gst::Caps) -> Result<gst::Element> {
    let filter = make("capsfilter")?;
    filter.set_property("caps", caps);
    Ok(filter)
}

/// Decodes the slate PNG once into a single canvas-sized raw frame.
pub(super) fn load_slate(path: &str, canvas: &gst::Caps) -> Result<gst::Buffer> {
    // A single PNG has no frame rate or interlaced fields.
    let mut progressive = canvas.clone();
    if let Some(s) = progressive.make_mut().structure_mut(0) {
        s.remove_fields(["framerate", "field-order"]);
        s.set("interlace-mode", "progressive");
    }
    let description = format!(
        "filesrc name=file ! pngdec ! videoconvert ! videoscale add-borders=true \
         ! appsink name=out sync=false caps=\"{progressive}\""
    );
    let pipeline = gst::parse::launch(&description)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("slate pipeline"))?;
    // Set via property so special characters in `path` are not parsed as launch syntax.
    pipeline
        .by_name("file")
        .context("slate filesrc")?
        .set_property("location", path);
    let sink = pipeline
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .context("slate appsink")?;
    pipeline.set_state(gst::State::Playing)?;
    let sample = sink.try_pull_sample(SLATE_DECODE_TIMEOUT);
    pipeline.set_state(gst::State::Null)?;
    sample
        .and_then(|s| s.buffer_owned())
        .with_context(|| format!("decode slate image '{path}'"))
}

/// One black canvas, which shows when no slate is configured.
pub(super) fn black_picture(canvas: &gst::Caps) -> Result<gst::Buffer> {
    let info = gst_video::VideoInfo::from_caps(canvas).context("canvas layout")?;
    let buffer = gst::Buffer::with_size(info.size()).context("black picture")?;
    let mut frame = gst_video::VideoFrame::from_buffer_writable(buffer, &info)
        .map_err(|_| anyhow!("map the black picture"))?;
    for plane in 0..info.n_planes() {
        // Limited range puts black at 16 and colorless at 128. The first plane is luma.
        let level = if plane == 0 { 16 } else { 128 };
        frame.plane_data_mut(plane)?.fill(level);
    }
    Ok(frame.into_buffer())
}

/// Return the live layer’s control pad and the tee that hands the picture to each profile.
pub(super) fn build_video_input(
    pipeline: &gst::Pipeline,
    canvas: &gst::Caps,
    live: &gst_app::AppSrc,
    slate: gst::Buffer,
) -> Result<(gst::Pad, gst::Element)> {
    let switch: gst::Element = PictureSwitch::new(slate).upcast();
    // The thread takes this name.
    switch.set_property("name", "picture");
    let filter = capsfilter(canvas)?;
    let tee = make("tee")?;
    pipeline.add_many([live.upcast_ref(), &switch, &filter, &tee])?;
    gst::Element::link_many([&switch, &filter, &tee])?;

    let pad = switch
        .request_pad_simple("sink_%u")
        .context("live video pad")?;
    // Hold the last frame through short gaps; the contingency machine decides when to cut.
    pad.set_property("max-last-buffer-repeat", u64::MAX);
    live.static_pad("src")
        .context("live video src")?
        .link(&pad)?;
    Ok((pad, tee))
}

/// Link one profile to the tee through its own five-frame queue. Return its encoded sink.
pub(super) fn build_video_encoder(
    pipeline: &gst::Pipeline,
    tee: &gst::Element,
    cfg: &ProgramConfig,
    profile: &VideoProfile,
    card: Option<&Card>,
    queue_name: &str,
) -> Result<gst_app::AppSink> {
    // The thread takes this name, which tells it apart in top, gdb, and the tests.
    let queue = gst::ElementFactory::make("queue")
        .name(queue_name)
        .property("max-size-buffers", 5u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()?;
    let raw = gst::Caps::builder("video/x-raw")
        .field("format", encoder::preferred_raw_format(profile.encoder))
        .field("width", profile.resolution.width as i32)
        .field("height", profile.resolution.height as i32)
        .field(
            "framerate",
            gst::Fraction::new(profile.fps.num as i32, profile.fps.den as i32),
        )
        .build();
    let encoder = encoder::build(profile, cfg.output_interlaced())?;
    let (parser, media) = match profile.codec {
        VideoCodec::H264 => ("h264parse", "video/x-h264"),
        VideoCodec::H265 => ("h265parse", "video/x-h265"),
        VideoCodec::Av1 => ("av1parse", "video/x-av1"),
    };
    let parse = make(parser)?;
    let (stream_format, alignment) = match profile.codec {
        // Open Bitstream Units grouped per temporal unit.
        VideoCodec::Av1 => ("obu-stream", "tu"),
        VideoCodec::H264 | VideoCodec::H265 => {
            // Repeat parameter sets (SPS/PPS, plus VPS for H.265) before every keyframe so late-joining destinations can decode.
            parse.set_property("config-interval", -1i32);
            // Annex B byte stream aligned to one coded picture per buffer.
            ("byte-stream", "au")
        }
    };
    let mut units = gst::Caps::builder(media)
        .field("stream-format", stream_format)
        .field("alignment", alignment);
    if let Some(name) = encoder::required_profile(profile) {
        units = units.field("profile", name);
    }
    let sink = unit_sink(&units.build());
    let mut chain = vec![queue];
    let canvas_size = cfg.input.video.format.resolution;
    let scaler = card
        .filter(|_| can_stay_on_card(cfg, profile) && profile.resolution != canvas_size)
        .and_then(|card| card.scaler(canvas_size, profile.resolution));
    let on_this_card = card.filter(|_| takes_canvas(cfg, profile) || scaler.is_some());
    if let Some(card) = on_this_card {
        card.hand_over_to(&encoder)?;
        // The rate comes first, so that no picture is scaled in vain.
        chain.push(make("videorate")?);
        chain.extend(scaler);
        chain.push(capsfilter(&on_card(&raw))?);
    } else {
        if card.is_some() {
            chain.push(make("cudadownload")?);
        }
        let scaler = make("videoscale")?;
        // The default, bilinear, blurs a 1080p picture on its way to 720p.
        scaler.set_property_from_str("method", "catrom");
        chain.extend([
            make("videoconvert")?,
            scaler,
            make("videorate")?,
            capsfilter(&raw)?,
        ]);
    }
    chain.extend([encoder, parse, sink.clone().upcast()]);
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    tee.link(&chain[0])?;
    Ok(sink)
}

fn unit_sink(caps: &gst::Caps) -> gst_app::AppSink {
    gst_app::AppSink::builder()
        .caps(caps)
        .sync(false)
        .async_(false)
        .build()
}

/// Hand timed samples to fan-out on the streaming thread. Skip samples without a
/// usable presentation time, format or buffer.
pub(super) fn forward_units(sink: &gst_app::AppSink, stream: StreamKey, on_unit: UnitHandler) {
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            if let Some(unit) = access_unit(&sample, stream) {
                on_unit(unit);
            }
            Ok(gst::FlowSuccess::Ok)
        })
        .build();
    sink.set_callbacks(callbacks);
}

fn access_unit(sample: &gst::Sample, stream: StreamKey) -> Option<AccessUnit> {
    let buffer = sample.buffer_owned()?;
    let pts = running_time_ns(sample, buffer.pts()?)?;
    // AV1 units come in display order, and FLV has no separate decoding time for them.
    let has_decoding_time = !sample.caps()?.structure(0)?.has_name("video/x-av1");
    let dts = buffer
        .dts()
        .filter(|_| has_decoding_time)
        .and_then(|dts| running_time_ns(sample, dts))
        .unwrap_or(pts);
    let is_keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
    Some(AccessUnit {
        stream,
        caps: sample.caps_owned()?,
        buffer,
        stamp: Stamp { pts, dts },
        is_keyframe,
        enhanced: Default::default(),
    })
}

/// Applies the switch to a mixer's live pads right before each output block is mixed.
/// When `mute` is true, audio pads are muted whenever output is not `OnAir::Live`.
pub(super) fn follow_switch(
    live_pads: &[gst::Pad],
    medium: Medium,
    air_switch: &Arc<Mutex<AirSwitch>>,
    mute: bool,
) {
    let show = move |pads: &[gst::Pad], on_air: OnAir| {
        let is_live = on_air == OnAir::Live;
        for pad in pads {
            match medium {
                Medium::Video => pad.set_property("visible", on_air != OnAir::Slate),
                Medium::Audio => pad.set_property("mute", mute && !is_live),
            }
        }
    };
    let Some(mixer) = live_pads.first().and_then(|pad| pad.parent_element()) else {
        return;
    };
    show(live_pads, OnAir::Slate);
    mixer.set_property("emit-signals", true);
    let pads: Vec<_> = live_pads.iter().map(|pad| pad.downgrade()).collect();
    let air_switch = air_switch.clone();
    let shown = Mutex::new(OnAir::Slate);
    mixer.connect("samples-selected", false, move |args| {
        // Argument 2 of `samples-selected` is the output buffer's running time in ns.
        let position_ns = i64::try_from(args.get(2)?.get::<u64>().ok()?).ok()?;
        let wanted = lock(&air_switch).advance(medium, position_ns);
        let mut shown = lock(&shown);
        if *shown != wanted {
            let pads: Vec<_> = pads.iter().filter_map(|pad| pad.upgrade()).collect();
            show(&pads, wanted);
            *shown = wanted;
        }
        None
    });
}

/// Build one raw source and mixer pad per mapped track. The sink delivers all
/// program channels in blocks sized for AAC encoding.
pub(super) fn build_audio_bus(
    pipeline: &gst::Pipeline,
    channels: u16,
    tracks: usize,
    latency_ns: i64,
) -> Result<(Vec<gst_app::AppSrc>, Vec<gst::Pad>, gst_app::AppSink)> {
    let caps = bus_caps(channels);
    let mixer = gst::ElementFactory::make("audiomixer")
        .property("force-live", true)
        .property(
            "output-buffer-duration-fraction",
            gst::Fraction::new(
                AAC_FRAME_SAMPLES as i32,
                CANONICAL_AUDIO_SAMPLE_RATE_HZ as i32,
            ),
        )
        .build()
        .context("create audiomixer")?;
    let sink = unit_sink(&caps);
    pipeline.add_many([&mixer, sink.upcast_ref()])?;
    mixer.link_filtered(&sink, &caps)?;
    let mut sources = Vec::with_capacity(tracks);
    let mut pads = Vec::with_capacity(tracks);
    for _ in 0..tracks {
        let source = live_source(&caps, latency_ns, MAX_RAW_AUDIO_QUEUE);
        pipeline.add(&source)?;
        let pad = mixer
            .request_pad_simple("sink_%u")
            .context("audio bus pad")?;
        source
            .static_pad("src")
            .context("live audio src")?
            .link(&pad)?;
        sources.push(source);
        pads.push(pad);
    }
    Ok((sources, pads, sink))
}

/// Connect one destination’s stereo source to an AAC encoder and the shared unit handler.
pub(super) fn build_track_encoder(
    pipeline: &gst::Pipeline,
    index: usize,
    spec: TrackSpec,
    on_unit: UnitHandler,
) -> Result<TrackChain> {
    let source = live_source(&stereo_caps(), 0, MAX_RAW_AUDIO_QUEUE);
    // Its streaming thread encodes and takes this name.
    source.set_property("name", format!("aac{index}"));
    let encoder = make("avenc_aac")?;
    encoder.set_property("bitrate", (spec.bitrate_kbps * 1000) as i32);
    let sink = unit_sink(
        // Raw framed AAC (no ADTS header) matches both muxers and the silent filler in fan-out.
        &gst::Caps::builder("audio/mpeg")
            .field("mpegversion", 4i32)
            .field("stream-format", "raw")
            .field("framed", true)
            .build(),
    );
    let chain = [
        source.clone().upcast(),
        make("audioconvert")?,
        encoder,
        make("aacparse")?,
        sink.clone().upcast(),
    ];
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    forward_units(&sink, StreamKey::Audio(index), on_unit);
    Ok(TrackChain {
        destination_id: spec.destination_id,
        track_index: spec.track_index,
        source,
    })
}
