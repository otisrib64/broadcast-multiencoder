//! Keep pictures in the memory of the graphics card (CUDA) between its decoder and encoder.
//!
//! Elements share a picture only if they share the CUDA context. GStreamer finds one inside
//! each pipeline by itself, but input sessions and the program are separate pipelines, so one
//! context is opened here and handed to all of them. It belongs to this process alone.

use anyhow::{Context, Result};
use bme_core::config::InputType;
use bme_core::{ProgramConfig, VideoEncoder, VideoProfile};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::program::encoder;

const MEMORY: &str = "memory:CUDAMemory";
const CONTEXT: &str = "gst.cuda.context";
const UPLOAD_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

#[derive(Clone)]
pub struct Card {
    context: gst::Context,
}

impl Card {
    /// None without a usable card or driver: pictures then travel through main memory.
    pub fn open() -> Option<Self> {
        let pipeline = gst::Pipeline::new();
        let upload = gst::ElementFactory::make("cudaupload").build().ok()?;
        pipeline.add(&upload).ok()?;
        // The element opens the context on its way to PAUSED and the pipeline remembers it.
        let opened = pipeline.set_state(gst::State::Paused);
        let context = pipeline.context(CONTEXT);
        let _ = pipeline.set_state(gst::State::Null);
        opened.ok()?;
        context.map(|context| Self { context })
    }

    /// Call before the pipeline leaves the NULL state. Elements added later get it too.
    pub fn attach(&self, pipeline: &gst::Pipeline) {
        pipeline.set_context(&self.context);
    }

    /// Copy one picture with the layout `canvas` from main memory to the card.
    pub fn upload(&self, picture: gst::Buffer, canvas: &gst::Caps) -> Result<gst::Buffer> {
        let source = gst_app::AppSrc::builder()
            .caps(canvas)
            .format(gst::Format::Time)
            .build();
        let upload = gst::ElementFactory::make("cudaupload").build()?;
        let sink = gst_app::AppSink::builder()
            .caps(&on_card(canvas))
            .sync(false)
            .build();
        let pipeline = gst::Pipeline::new();
        self.attach(&pipeline);
        let chain = [source.upcast_ref(), &upload, sink.upcast_ref()];
        pipeline.add_many(chain)?;
        gst::Element::link_many(chain)?;
        pipeline.set_state(gst::State::Playing)?;
        let pushed = source.push_buffer(picture);
        let sample = pushed
            .ok()
            .and_then(|_| sink.try_pull_sample(UPLOAD_TIMEOUT));
        pipeline.set_state(gst::State::Null)?;
        sample
            .and_then(|sample| sample.buffer_owned())
            .context("upload a picture to the card")
    }
}

/// The same format in the memory of the card.
pub fn on_card(caps: &gst::Caps) -> gst::Caps {
    let mut caps = caps.clone();
    for index in 0..caps.size() {
        caps.make_mut()
            .set_features(index, Some(gst::CapsFeatures::new([MEMORY])));
    }
    caps
}

pub fn is_on_card(caps: &gst::CapsRef) -> bool {
    caps.features(0)
        .is_some_and(|features| features.contains(MEMORY))
}

/// Whether this profile encodes the canvas as it is, without going through main memory.
pub fn takes_canvas(cfg: &ProgramConfig, profile: &VideoProfile) -> bool {
    profile.encoder == VideoEncoder::Nvenc
        && profile.resolution == cfg.input.video.format.resolution
}

/// Worth it when a decoder may leave its pictures on the card and an encoder takes them from
/// there. Capture cards, the deinterlacer and the scaler work in main memory.
pub fn is_useful(cfg: &ProgramConfig, profiles: &[&VideoProfile]) -> bool {
    let canvas_format = profiles
        .first()
        .map(|first| encoder::preferred_raw_format(first.encoder));
    cfg.input.input_type == InputType::Srt
        && !cfg.input.video.is_interlaced()
        && canvas_format == Some(encoder::preferred_raw_format(VideoEncoder::Nvenc))
        && profiles.iter().any(|profile| takes_canvas(cfg, profile))
}
