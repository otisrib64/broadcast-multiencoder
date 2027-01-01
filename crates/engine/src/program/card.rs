//! Keep pictures in the memory of the graphics card (CUDA) between its decoder and encoder.
//!
//! Elements share a picture only if they share the CUDA context. GStreamer finds one inside
//! each pipeline by itself, but input sessions and the program are separate pipelines, so one
//! context is opened here and handed to all of them. It belongs to this process alone.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use bme_core::config::InputType;
use bme_core::{ProgramConfig, Resolution, VideoEncoder, VideoProfile};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use crate::program::encoder;
use crate::program::pipeline::lock;
use cuda::{Handover, Kernels};
pub use deinterlacer::{Deinterlacer, Fields};
use scaler::CardScaler;

mod cuda;
mod deinterlacer;
mod scaler;

const MEMORY: &str = "memory:CUDAMemory";
const CONTEXT: &str = "gst.cuda.context";
const UPLOAD_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(5);

#[derive(Clone)]
pub struct Card {
    context: gst::Context,
    /// None if the card or its driver does not take our programs.
    kernels: Option<Arc<Kernels>>,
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
        let context = context?;
        let kernels = context
            .structure()
            .get::<gst::glib::Object>(CONTEXT)
            .map_err(anyhow::Error::from)
            .and_then(Kernels::load)
            .inspect_err(|err| gst::warning!(gst::CAT_DEFAULT, "No kernels on the card: {err:#}"));
        Some(Self {
            context,
            kernels: kernels.ok(),
        })
    }

    /// Call before the pipeline leaves the NULL state. Elements added later get it too.
    pub fn attach(&self, pipeline: &gst::Pipeline) {
        pipeline.set_context(&self.context);
    }

    /// Makes the same pictures as `videoscale`. None if this card or these sizes need the
    /// processor.
    pub fn scaler(&self, from: Resolution, to: Resolution) -> Option<gst::Element> {
        let scaler = CardScaler::new(self.kernels.as_ref()?, from, to);
        let scaler = scaler.inspect_err(|err| {
            gst::warning!(gst::CAT_DEFAULT, "Scaling on the processor: {err:#}");
        });
        Some(scaler.ok()?.upcast())
    }

    /// Makes the same pictures as `deinterlace`. None if this card needs the processor for it.
    pub fn deinterlacer(&self) -> Option<Deinterlacer> {
        Deinterlacer::new(self.kernels.as_ref()?).ok()
    }

    /// Lets a decoder write straight into pictures that encoders and kernels can take.
    /// `query` is its allocation query. False leaves the choice to the decoder.
    pub fn offer_buffers(&self, query: &mut gst::query::Allocation) -> bool {
        let (Some(kernels), Some(caps)) = (&self.kernels, query.get_owned().0) else {
            return false;
        };
        let Ok(offer) = kernels.pool(&caps, (0, 0)) else {
            return false;
        };
        query.add_allocation_pool(Some(&offer.pool), offer.size, 0, 0);
        query.add_allocation_meta::<gst_video::VideoMeta>(None);
        true
    }

    /// Spares the thread of `encoder` the wait for the decoder.
    pub fn hand_over_to(&self, encoder: &gst::Element) -> Result<()> {
        let Some(kernels) = self.kernels.clone() else {
            return Ok(());
        };
        let handover = Mutex::new(None::<Option<Handover>>);
        let pad = encoder.static_pad("sink").context("encoder sink pad")?;
        pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            let (Some(picture), Some(caps)) = (info.buffer(), pad.current_caps()) else {
                return gst::PadProbeReturn::Ok;
            };
            let mut handover = lock(&handover);
            // The encoder opens its queue on its way to work, so this asks late.
            let handover = handover.get_or_insert_with(|| {
                let mut query = gst::query::Allocation::new(Some(&caps), true);
                let pool = pad
                    .query(&mut query)
                    .then(|| query.allocation_pools().next());
                Handover::new(&kernels, &pool??.0?).ok()
            });
            let ordered = handover.as_ref().map(|handover| handover.order(picture));
            if let Some(Err(err)) = ordered {
                gst::warning!(gst::CAT_DEFAULT, "The encoder waits by itself: {err:#}");
            }
            gst::PadProbeReturn::Ok
        });
        Ok(())
    }

    /// Whether pictures can stay on this card all the way to an encoder.
    pub fn serves(&self, cfg: &ProgramConfig, profiles: &[&VideoProfile]) -> bool {
        if cfg.input.video.is_interlaced() && self.kernels.is_none() {
            return false;
        }
        let canvas = cfg.input.video.format.resolution;
        profiles.iter().any(|profile| {
            takes_canvas(cfg, profile)
                || (can_stay_on_card(cfg, profile)
                    && self.scaler(canvas, profile.resolution).is_some())
        })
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
    can_stay_on_card(cfg, profile) && profile.resolution == cfg.input.video.format.resolution
}

/// Whether this profile can take pictures on the card, scaled there if need be.
pub fn can_stay_on_card(cfg: &ProgramConfig, profile: &VideoProfile) -> bool {
    profile.encoder == VideoEncoder::Nvenc && !cfg.output_interlaced()
}

/// Worth it when a decoder may leave its pictures on the card and an encoder takes them from
/// there. Capture cards deliver to main memory, and so does the program when it keeps fields.
pub fn is_useful(cfg: &ProgramConfig, profiles: &[&VideoProfile]) -> bool {
    let canvas_format = profiles
        .first()
        .map(|first| encoder::preferred_raw_format(first.encoder));
    cfg.input.input_type == InputType::Srt
        && canvas_format == Some(encoder::preferred_raw_format(VideoEncoder::Nvenc))
        && profiles
            .iter()
            .any(|profile| can_stay_on_card(cfg, profile))
}
