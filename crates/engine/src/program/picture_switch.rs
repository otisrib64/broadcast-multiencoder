//! Put the live picture or the slate on air without touching a pixel.
//!
//! Both are opaque and have the size of the canvas, so all that `compositor` does to them is
//! copy one. This element shares its base class, which decides when to compose, how long to
//! wait for a picture and when to repeat the last one, and hands on the memory of the chosen
//! picture instead. It also works with pictures that live on the graphics card.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer::subclass::prelude::*;
use gstreamer_base as gst_base;
use gstreamer_base::subclass::prelude::*;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use gstreamer_video::subclass::prelude::*;
use gstreamer_video::subclass::AggregateFramesToken;

use crate::program::card::on_card;

glib::wrapper! {
    pub struct PictureSwitch(ObjectSubclass<imp::PictureSwitch>)
        @extends gst_video::VideoAggregator, gst_base::Aggregator, gst::Element, gst::Object;
}

glib::wrapper! {
    /// The live input. The slate shows while it is not `visible` or has no picture yet.
    pub struct LivePicture(ObjectSubclass<imp::LivePicture>)
        @extends gst_video::VideoAggregatorPad, gst_base::AggregatorPad, gst::Pad, gst::Object;
}

impl PictureSwitch {
    /// Composes at the pace of the pipeline clock even when no input arrives.
    /// `slate` must have the layout and the kind of memory of the canvas.
    pub fn new(slate: gst::Buffer) -> Self {
        let switch: Self = glib::Object::builder().property("force-live", true).build();
        switch.imp().slate.get_or_init(|| slate);
        switch
    }
}

mod imp {
    use super::*;

    pub struct LivePicture {
        is_visible: AtomicBool,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LivePicture {
        const NAME: &'static str = "BmeLivePicture";
        type Type = super::LivePicture;
        type ParentType = gst_video::VideoAggregatorPad;

        fn new() -> Self {
            Self {
                is_visible: AtomicBool::new(true),
            }
        }
    }

    impl ObjectImpl for LivePicture {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
                vec![glib::ParamSpecBoolean::builder("visible")
                    .default_value(true)
                    .build()]
            });
            &PROPERTIES
        }

        fn set_property(&self, _id: usize, value: &glib::Value, _pspec: &glib::ParamSpec) {
            if let Ok(is_visible) = value.get() {
                self.is_visible.store(is_visible, Ordering::Relaxed);
            }
        }

        fn property(&self, _id: usize, _pspec: &glib::ParamSpec) -> glib::Value {
            self.is_visible.load(Ordering::Relaxed).to_value()
        }
    }

    impl GstObjectImpl for LivePicture {}
    impl PadImpl for LivePicture {}
    impl AggregatorPadImpl for LivePicture {}

    impl VideoAggregatorPadImpl for LivePicture {
        /// The default maps the picture for reading, which would bring it down from the card.
        fn prepare_frame(
            &self,
            _aggregator: &gst_video::VideoAggregator,
            _token: &AggregateFramesToken,
            _buffer: &gst::Buffer,
        ) -> Option<gst_video::VideoFrame<gst_video::video_frame::Readable>> {
            None
        }
    }

    #[derive(Default)]
    pub struct PictureSwitch {
        pub(super) slate: OnceLock<gst::Buffer>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PictureSwitch {
        const NAME: &'static str = "BmePictureSwitch";
        type Type = super::PictureSwitch;
        type ParentType = gst_video::VideoAggregator;
    }

    impl ObjectImpl for PictureSwitch {}
    impl GstObjectImpl for PictureSwitch {}

    impl ElementImpl for PictureSwitch {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
                gst::subclass::ElementMetadata::new(
                    "Picture switch",
                    "Filter/Editor/Video",
                    "Passes on the live picture or the slate at a steady pace",
                    "Broadcast Multi-Encoder",
                )
            });
            Some(&*METADATA)
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                let caps = canvas_formats();
                let source = gst::PadTemplate::with_gtype(
                    "src",
                    gst::PadDirection::Src,
                    gst::PadPresence::Always,
                    &caps,
                    gst_base::AggregatorPad::static_type(),
                );
                let live = gst::PadTemplate::with_gtype(
                    "sink_%u",
                    gst::PadDirection::Sink,
                    gst::PadPresence::Request,
                    &caps,
                    super::LivePicture::static_type(),
                );
                source.into_iter().chain(live).collect()
            });
            &TEMPLATES
        }
    }

    /// Any picture format would do. The base class wants them spelled out.
    fn canvas_formats() -> gst::Caps {
        let mut caps = gst_video::VideoCapsBuilder::new()
            .format_list([gst_video::VideoFormat::Nv12, gst_video::VideoFormat::I420])
            .build();
        let uploaded = on_card(&caps);
        caps.make_mut().append(uploaded);
        caps
    }

    impl AggregatorImpl for PictureSwitch {
        /// It allocates no picture, so the pool that an encoder offers would only hold memory.
        fn decide_allocation(
            &self,
            query: &mut gst::query::Allocation,
        ) -> Result<(), gst::LoggableError> {
            while query.allocation_pools().next().is_some() {
                query.remove_nth_allocation_pool(0);
            }
            Ok(())
        }
    }

    impl VideoAggregatorImpl for PictureSwitch {
        /// Empty until the picture is known: the base class announces the position of this picture
        /// (`samples-selected`) after this call, and the answer may cut to the other picture.
        fn create_output_buffer(&self) -> Result<Option<gst::Buffer>, gst::FlowError> {
            Ok(Some(gst::Buffer::new()))
        }

        fn aggregate_frames(
            &self,
            token: &AggregateFramesToken,
            outbuf: &mut gst::BufferRef,
        ) -> Result<gst::FlowSuccess, gst::FlowError> {
            let live = self
                .obj()
                .sink_pads()
                .into_iter()
                .filter_map(|pad| pad.downcast::<super::LivePicture>().ok())
                .filter(|pad| pad.imp().is_visible.load(Ordering::Relaxed))
                .find_map(|pad| pad.current_buffer(token));
            let picture = live
                .as_ref()
                .or(self.slate.get())
                .ok_or(gst::FlowError::Error)?;
            share_picture(picture, outbuf).map_err(|_| gst::FlowError::Error)
        }
    }

    /// Refers to the same memory. Copies the plane layout but no other metadata, such as
    /// captions, which the encoder would otherwise put on air.
    fn share_picture(
        picture: &gst::BufferRef,
        outbuf: &mut gst::BufferRef,
    ) -> Result<gst::FlowSuccess, glib::BoolError> {
        picture.copy_into(outbuf, gst::BufferCopyFlags::MEMORY, ..)?;
        if let Some(layout) = picture.meta::<gst_video::VideoMeta>() {
            gst_video::VideoMeta::add_full(
                outbuf,
                layout.video_frame_flags(),
                layout.format(),
                layout.width(),
                layout.height(),
                layout.offset(),
                layout.stride(),
            )?;
        }
        Ok(gst::FlowSuccess::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer_app as gst_app;

    const SIZE: usize = 64 * 48 * 3 / 2;

    fn picture(level: u8) -> gst::Buffer {
        gst::Buffer::from_slice([level; SIZE])
    }

    /// Runs live pictures at 25 fps through a mixer and returns time and bytes of what comes out.
    fn run(mixer: &gst::Element, live: &[(u64, u8)], is_visible: bool) -> Vec<(u64, Vec<u8>)> {
        let caps = gst_video::VideoCapsBuilder::new()
            .format(gst_video::VideoFormat::Nv12)
            .width(64)
            .height(48)
            .framerate(gst::Fraction::new(25, 1))
            .build();
        let source = gst_app::AppSrc::builder()
            .caps(&caps)
            .format(gst::Format::Time)
            .is_live(true)
            .build();
        source.set_latency(gst::ClockTime::from_mseconds(100), gst::ClockTime::NONE);
        let sink = gst_app::AppSink::builder().caps(&caps).sync(false).build();
        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([source.upcast_ref(), mixer, sink.upcast_ref()])
            .unwrap();
        mixer.link(&sink).unwrap();
        let pad = mixer.request_pad_simple("sink_%u").unwrap();
        pad.set_property("max-last-buffer-repeat", u64::MAX);
        if pad.find_property("visible").is_some() {
            pad.set_property("visible", is_visible);
        }
        source.static_pad("src").unwrap().link(&pad).unwrap();
        for (slot, level) in live {
            let mut buffer = picture(*level);
            let at = gst::ClockTime::from_mseconds(slot * 40 + 20);
            buffer.get_mut().unwrap().set_pts(at);
            source.push_buffer(buffer).unwrap();
        }
        pipeline.set_state(gst::State::Playing).unwrap();
        let pulled = (0..10).map(|_| {
            let sample = sink.pull_sample().unwrap();
            let buffer = sample.buffer().unwrap();
            let bytes = buffer.map_readable().unwrap().to_vec();
            (buffer.pts().unwrap().mseconds(), bytes)
        });
        let pictures = pulled.collect();
        pipeline.set_state(gst::State::Null).unwrap();
        pictures
    }

    /// With a picture missing and one late, both must repeat the same ones at the same times.
    #[test]
    fn shows_the_same_pictures_at_the_same_times_as_compositor() {
        gst::init().unwrap();
        let live: Vec<_> = [0, 1, 2, 5, 6, 8].map(|n| (n, 30 + 10 * n as u8)).into();
        let compositor = gst::ElementFactory::make("compositor")
            .property("force-live", true)
            .property_from_str("background", "black")
            .build()
            .unwrap();
        let switch: gst::Element = PictureSwitch::new(picture(200)).upcast();
        // GStreamer 1.24 may repeat the first slot and skip the second, in either of them.
        let steady = |mixer: &gst::Element| {
            let mut pictures = run(mixer, &live, true);
            pictures.retain(|(at, _)| (80..=320).contains(at));
            pictures
        };
        let pictures = steady(&switch);
        assert_eq!(pictures.len(), 7);
        assert!(pictures == steady(&compositor));
    }

    #[test]
    fn shows_the_slate_while_live_is_hidden_or_has_not_started() {
        gst::init().unwrap();
        for (live, is_visible) in [(vec![(0, 30)], false), (vec![], true)] {
            let switch: gst::Element = PictureSwitch::new(picture(200)).upcast();
            for (_, bytes) in run(&switch, &live, is_visible) {
                assert!(bytes.iter().all(|&byte| byte == 200));
            }
        }
    }
}
