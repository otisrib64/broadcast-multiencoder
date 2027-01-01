//! Turn each field into a picture on the card, to the bytes and times that `deinterlace` gives.

use std::sync::Arc;

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use gstreamer_video::{VideoBufferFlags, VideoFieldOrder, VideoInterlaceMode};

use super::cuda::{Event, Kernels};

pub struct Deinterlacer {
    kernels: Arc<Kernels>,
    done: Event,
}

/// Where fields of one format go.
pub struct Fields {
    info: gst_video::VideoInfo,
    /// What the pictures are: progressive, at twice the rate.
    pub caps: gst::Caps,
    pool: gst::BufferPool,
}

impl Drop for Fields {
    fn drop(&mut self) {
        let _ = self.pool.set_active(false);
    }
}

impl Deinterlacer {
    pub(super) fn new(kernels: &Arc<Kernels>) -> Result<Self> {
        Ok(Self {
            kernels: kernels.clone(),
            done: kernels.event()?,
        })
    }

    /// `offer` answers an allocation query as the encoder does, whose buffers save a copy.
    pub fn prepare(
        &self,
        interlaced: &gst::CapsRef,
        offer: impl FnOnce(&mut gst::QueryRef) -> bool,
    ) -> Result<Fields> {
        let info = gst_video::VideoInfo::from_caps(interlaced)?;
        let mut caps = interlaced.to_owned();
        if let Some(structure) = caps.make_mut().structure_mut(0) {
            structure.set("interlace-mode", "progressive");
            structure.set("framerate", info.fps() * 2);
            structure.remove_field("field-order");
        }
        let mut query = gst::query::Allocation::new(Some(&caps), true);
        let offered = offer(&mut query)
            .then(|| query.allocation_pools().next()?.0)
            .flatten();
        let pool = offered.context("no buffers from the encoder")?;
        pool.set_active(true)?;
        Ok(Fields { info, caps, pool })
    }

    /// One picture per field in the order of time, or the picture itself if it has no fields.
    /// None for what only `deinterlace` can handle.
    pub fn split(&self, picture: &gst::BufferRef, to: &Fields) -> Option<Result<Vec<gst::Buffer>>> {
        let flags = picture.video_flags();
        let is_mixed = to.info.interlace_mode() == VideoInterlaceMode::Mixed;
        if is_mixed && !flags.contains(VideoBufferFlags::INTERLACED) {
            return Some(Ok(vec![picture.copy()]));
        }
        if flags.contains(VideoBufferFlags::ONEFIELD) {
            return None;
        }
        let is_top_first = to.info.field_order() == VideoFieldOrder::TopFieldFirst
            || flags.contains(VideoBufferFlags::TFF);
        let parities = if is_top_first { [0, 1] } else { [1, 0] };
        let fields = parities.into_iter().zip([0, 1]);
        Some(
            fields
                .map(|(parity, position)| self.picture(picture, to, parity, position))
                .collect(),
        )
    }

    fn picture(
        &self,
        input: &gst::BufferRef,
        to: &Fields,
        parity: u32,
        position: u32,
    ) -> Result<gst::Buffer> {
        let fps = to.info.fps();
        let (rate, per) = (fps.numer() as u64, fps.denom() as u64);
        let duration = gst::ClockTime::SECOND.mul_div_floor(per, 2 * rate);
        let mut output = to.pool.acquire_buffer(None)?;
        let buffer = output.make_mut();
        let size = (to.info.width(), to.info.height());
        self.kernels
            .deinterlace(input, buffer, size, parity, &self.done)?;
        let later = duration.unwrap_or_default() * u64::from(position);
        buffer.set_pts(input.pts().map(|pts| pts + later));
        buffer.set_duration(duration);
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{on_card, Card};
    use super::*;
    use gstreamer_app::{AppSink, AppSrc};

    /// Runs `pictures` through `elements` and returns time and bytes of what comes out.
    fn run(card: &Card, elements: &str, caps: &gst::Caps, pictures: &[gst::Buffer]) -> Vec<Out> {
        let launch =
            format!("appsrc name=in format=time ! {elements} ! appsink name=out sync=false");
        let pipeline: gst::Pipeline = gst::parse::launch(&launch).unwrap().downcast().unwrap();
        card.attach(&pipeline);
        let source: AppSrc = pipeline.by_name("in").unwrap().downcast().unwrap();
        let sink: AppSink = pipeline.by_name("out").unwrap().downcast().unwrap();
        source.set_caps(Some(caps));
        pipeline.set_state(gst::State::Playing).unwrap();
        for picture in pictures {
            source.push_buffer(picture.clone()).unwrap();
        }
        source.end_of_stream().unwrap();
        let mut results = Vec::new();
        while let Ok(sample) = sink.pull_sample() {
            let buffer = sample.buffer_owned().unwrap();
            let bytes = if buffer.peek_memory(0).is_type("gst.cuda.memory") {
                Vec::new()
            } else {
                buffer.map_readable().unwrap().to_vec()
            };
            results.push(Out {
                at: (buffer.pts(), buffer.duration()),
                buffer,
                bytes,
            });
        }
        pipeline.set_state(gst::State::Null).unwrap();
        results
    }

    struct Out {
        at: (Option<gst::ClockTime>, Option<gst::ClockTime>),
        buffer: gst::Buffer,
        bytes: Vec<u8>,
    }

    #[test]
    fn makes_the_pictures_of_deinterlace() {
        gst::init().unwrap();
        let Some((card, deinterlacer)) = Card::open().and_then(|card| {
            gst::ElementFactory::find("deinterlace")?;
            let deinterlacer = card.deinterlacer()?;
            Some((card, deinterlacer))
        }) else {
            eprintln!("skipped: no card that runs kernels, or no `deinterlace` to compare with");
            return;
        };
        for (mode, order, is_marked) in [
            ("interleaved", Some("top-field-first"), true),
            ("interleaved", Some("bottom-field-first"), true),
            ("interleaved", None, true),
            ("mixed", None, true),
            ("mixed", None, false),
        ] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "NV12")
                .field("width", 1920i32)
                .field("height", 1080i32)
                .field("framerate", gst::Fraction::new(30000, 1001))
                .field("interlace-mode", mode)
                .field_if_some("field-order", order)
                .build();
            let noise = |n: u32| (n.wrapping_mul(2_654_435_761) >> 24) as u8;
            let pictures: Vec<_> = (0..3u32)
                .map(|index| {
                    let start = index * 7919;
                    let bytes: Vec<u8> = (start..start + 1920 * 1620).map(noise).collect();
                    let mut buffer = gst::Buffer::from_mut_slice(bytes);
                    let writable = buffer.get_mut().unwrap();
                    writable.set_pts(gst::ClockTime::from_nseconds(33_366_667) * u64::from(index));
                    if is_marked {
                        let flags = VideoBufferFlags::INTERLACED | VideoBufferFlags::TFF;
                        writable.set_video_flags(flags);
                    }
                    buffer
                })
                .collect();
            let wanted = run(&card, "deinterlace fields=all", &caps, &pictures);

            let up = "cudaupload ! video/x-raw(memory:CUDAMemory)";
            let uploaded = run(&card, up, &caps, &pictures);
            let pool = card.kernels.as_ref().unwrap().pool().unwrap();
            let offer = |query: &mut gst::QueryRef| {
                let gst::QueryViewMut::Allocation(query) = query.view_mut() else {
                    return false;
                };
                let caps = query.get_owned().0;
                let mut config = pool.config();
                config.set_params(caps.as_ref(), 1920 * 1620, 0, 0);
                pool.set_config(config).unwrap();
                query.add_allocation_pool(Some(&pool), 1920 * 1620, 0, 0);
                true
            };
            let fields = deinterlacer.prepare(&on_card(&caps), offer).unwrap();
            let split: Vec<_> = uploaded
                .iter()
                .flat_map(|picture| {
                    deinterlacer
                        .split(&picture.buffer, &fields)
                        .unwrap()
                        .unwrap()
                })
                .collect();
            let made = run(&card, "cudadownload ! video/x-raw", &fields.caps, &split);

            let case = format!("{mode} {order:?} {is_marked}");
            assert_eq!(wanted.len(), if is_marked { 6 } else { 3 }, "{case}");
            assert_eq!(made.len(), wanted.len(), "{case}");
            for (made, wanted) in made.iter().zip(&wanted) {
                assert_eq!(made.at.0, wanted.at.0, "{case}");
                assert!(made.bytes == wanted.bytes, "{case} at {:?}", made.at.0);
            }
        }
    }
}
