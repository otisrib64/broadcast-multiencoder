//! Scale pictures on the card to exactly the bytes that `videoscale` makes of them.
//!
//! The image has no scaler for the card: the one of GStreamer needs a proprietary compiler
//! library at run time. This one takes its weights from the same library as `videoscale`.

use std::sync::{Arc, LazyLock, OnceLock};

use anyhow::{ensure, Result};
use bme_core::Resolution;
use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer::subclass::prelude::*;
use gstreamer_base as gst_base;
use gstreamer_base::subclass::prelude::*;
use gstreamer_base::subclass::BaseTransformMode;
use gstreamer_video as gst_video;

use super::cuda::{configure, Event, Kernels, PlaneScale, Table};
use super::on_card;

/// Fraction bits of the weights that `videoscale` uses for 8-bit pictures.
const PRECISION: u32 = 6;

glib::wrapper! {
    pub struct CardScaler(ObjectSubclass<imp::CardScaler>)
        @extends gst_base::BaseTransform, gst::Element, gst::Object;
}

impl CardScaler {
    /// For NV12. Fails for sizes at which `videoscale` works in another way.
    pub fn new(kernels: &Arc<Kernels>, from: Resolution, to: Resolution) -> Result<Self> {
        ensure!(
            from.width * to.height == to.width * from.height,
            "a new shape needs borders"
        );
        let scale = Scale::new(kernels, from, to)?;
        let scaler: Self = glib::Object::new();
        scaler.imp().scale.get_or_init(|| scale);
        Ok(scaler)
    }
}

struct Scale {
    kernels: Arc<Kernels>,
    from: Resolution,
    to: Resolution,
    planes: [PlaneScale; 2],
    done: Event,
    _tables: Vec<Table>,
}

impl Scale {
    fn new(kernels: &Arc<Kernels>, from: Resolution, to: Resolution) -> Result<Self> {
        let mut tables = Vec::new();
        let mut plane = |step: u32, is_luma: bool| -> Result<PlaneScale> {
            let size = |size: Resolution| (size.width.div_ceil(step), size.height.div_ceil(step));
            let ((from_x, from_y), (to_x, to_y)) = (size(from), size(to));
            let x = Weights::new(is_luma, from_x, to_x)?;
            let y = Weights::new(is_luma, from_y, to_y)?;
            let mut store = |values: &[i32]| -> Result<u64> {
                let table = kernels.table(values)?;
                let address = table.address;
                tables.push(table);
                Ok(address)
            };
            Ok(PlaneScale {
                width: to_x as i32,
                height: to_y as i32,
                step: step as i32,
                taps_x: x.taps,
                first_x: store(&x.first)?,
                weight_x: store(&x.weights)?,
                taps_y: y.taps,
                first_y: store(&y.first)?,
                weight_y: store(&y.weights)?,
                // `gst_video_scaler_2d` begins with the direction that leaves it less to do.
                rows_first: i32::from(y.first.last().is_some_and(|&last| last > to_y as i32)),
            })
        };
        let planes = [plane(1, true)?, plane(2, false)?];
        Ok(Self {
            kernels: kernels.clone(),
            from,
            to,
            planes,
            done: kernels.event()?,
            _tables: tables,
        })
    }
}

/// How one direction of a plane is put together from the input.
struct Weights {
    taps: i32,
    /// Per output pixel, the first input pixel that counts.
    first: Vec<i32>,
    /// Per output pixel, `taps` weights.
    weights: Vec<i32>,
}

impl Weights {
    /// As `videoscale method=catrom` does, which applies the method to luma only.
    fn new(is_luma: bool, from: u32, to: u32) -> Result<Self> {
        use gst_video::ffi::*;
        ensure!(from != to, "one direction keeps its size");
        let method = if is_luma {
            GST_VIDEO_RESAMPLER_METHOD_CUBIC
        } else {
            GST_VIDEO_RESAMPLER_METHOD_LINEAR
        };
        let options = gst::Structure::builder("options")
            .field("GstVideoResampler.cubic-b", 0.0)
            .field("GstVideoResampler.cubic-c", 0.5)
            .build();
        let (mut first, mut weights) = (Vec::new(), Vec::new());
        // SAFETY: the scaler lives from its creation to `free`, each output index is in range,
        // and a weight list has as many entries as `get_coeff` reports.
        let taps = unsafe {
            let options = options.as_ptr().cast_mut();
            let scaler =
                gst_video_scaler_new(method, GST_VIDEO_SCALER_FLAG_NONE, 0, from, to, options);
            let mut taps = 0;
            for index in 0..to {
                let mut offset = 0;
                let list = gst_video_scaler_get_coeff(scaler, index, &mut offset, &mut taps);
                first.push(offset as i32);
                weights.extend(round_weights(std::slice::from_raw_parts(
                    list,
                    taps as usize,
                )));
            }
            gst_video_scaler_free(scaler);
            taps
        };
        ensure!(taps > 2, "`videoscale` rounds two weights in another way");
        Ok(Self {
            taps: taps as i32,
            first,
            weights,
        })
    }
}

/// Rounds weights so that they still add up to one. Searches the rounding offset that does it
/// by halving, which is how GStreamer chooses among the possible results.
fn round_weights(exact: &[f64]) -> Vec<i32> {
    let one = 1 << PRECISION;
    let (mut low, mut high, mut offset) = (0.0, 1.0, 0.5);
    let mut rounded = Vec::new();
    for _ in 0..64 {
        let round = |weight: &f64| (offset + weight * f64::from(one)).floor() as i32;
        rounded = exact.iter().map(round).collect();
        let sum: i32 = rounded.iter().sum();
        if sum == one || low == high {
            break;
        }
        if sum < one {
            low = offset;
            offset += (high - low) / 2.0;
        } else {
            high = offset;
            offset -= (high - low) / 2.0;
        }
    }
    rounded
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CardScaler {
        pub(super) scale: OnceLock<Scale>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CardScaler {
        const NAME: &'static str = "BmeCardScaler";
        type Type = super::CardScaler;
        type ParentType = gst_base::BaseTransform;
    }

    impl ObjectImpl for CardScaler {}
    impl GstObjectImpl for CardScaler {}

    impl ElementImpl for CardScaler {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
                gst::subclass::ElementMetadata::new(
                    "Card scaler",
                    "Filter/Converter/Video/Scaler/Hardware",
                    "Scales pictures in the memory of the graphics card",
                    "Broadcast Multi-Encoder",
                )
            });
            Some(&*METADATA)
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                let caps = gst::Caps::builder("video/x-raw").field("format", "NV12");
                let caps = on_card(&caps.build());
                [
                    ("sink", gst::PadDirection::Sink),
                    ("src", gst::PadDirection::Src),
                ]
                .into_iter()
                .filter_map(|(name, direction)| {
                    gst::PadTemplate::new(name, direction, gst::PadPresence::Always, &caps).ok()
                })
                .collect()
            });
            &TEMPLATES
        }
    }

    impl BaseTransformImpl for CardScaler {
        const MODE: BaseTransformMode = BaseTransformMode::NeverInPlace;
        const PASSTHROUGH_ON_SAME_CAPS: bool = false;
        const TRANSFORM_IP_ON_PASSTHROUGH: bool = false;

        fn transform_caps(
            &self,
            direction: gst::PadDirection,
            caps: &gst::Caps,
            filter: Option<&gst::Caps>,
        ) -> Option<gst::Caps> {
            let scale = self.scale.get()?;
            let other = match direction {
                gst::PadDirection::Sink => scale.to,
                _ => scale.from,
            };
            let mut caps = caps.clone();
            for structure in caps.make_mut().iter_mut() {
                structure.set("width", other.width as i32);
                structure.set("height", other.height as i32);
            }
            Some(match filter {
                Some(filter) => filter.intersect_with_mode(&caps, gst::CapsIntersectMode::First),
                None => caps,
            })
        }

        fn unit_size(&self, caps: &gst::Caps) -> Option<usize> {
            Some(gst_video::VideoInfo::from_caps(caps).ok()?.size())
        }

        /// Writes into the buffers of the encoder.
        fn decide_allocation(
            &self,
            query: &mut gst::query::Allocation,
        ) -> Result<(), gst::LoggableError> {
            let failed = |err: anyhow::Error| gst::loggable_error!(gst::CAT_RUST, "{err:#}");
            let missing = |what: &str| gst::loggable_error!(gst::CAT_RUST, "no {what}");
            let scale = self.scale.get().ok_or_else(|| missing("sizes"))?;
            let caps = query.get_owned().0.ok_or_else(|| missing("caps"))?;
            let offered = query.allocation_pools().next();
            let is_first = offered.is_none();
            let (pool, _, min, max) = offered.unwrap_or((None, 0, 0, 0));
            let is_on_card = |pool: &gst::BufferPool| pool.type_().name() == "GstCudaBufferPool";
            let (pool, size) = match pool.filter(is_on_card) {
                Some(pool) => {
                    let size = configure(&pool, &caps, (min, max), |_| {}).map_err(failed)?;
                    (pool, size)
                }
                None => {
                    let own = scale.kernels.pool(&caps, (min, max)).map_err(failed)?;
                    (own.pool, own.size)
                }
            };
            if is_first {
                query.add_allocation_pool(Some(&pool), size, min, max);
            } else {
                query.set_nth_allocation_pool(0, Some(&pool), size, min, max);
            }
            self.parent_decide_allocation(query)
        }

        fn transform(
            &self,
            input: &gst::Buffer,
            output: &mut gst::BufferRef,
        ) -> Result<gst::FlowSuccess, gst::FlowError> {
            let scale = self.scale.get().ok_or(gst::FlowError::NotNegotiated)?;
            let scaled = scale
                .kernels
                .scale(input, output, &scale.planes, &scale.done);
            if let Err(err) = scaled {
                // One picture less, and not the whole program. Without any, the watchdog acts.
                gst::warning!(gst::CAT_DEFAULT, imp = self, "Picture not scaled: {err:#}");
                return Ok(gst_base::BASE_TRANSFORM_FLOW_DROPPED);
            }
            Ok(gst::FlowSuccess::Ok)
        }
    }
}

#[cfg(test)]
mod tests {
    use gstreamer_video::prelude::*;

    use super::super::Card;
    use super::*;

    /// Noise reaches the extremes where rounding and clipping show.
    const SOURCE: &str = "videotestsrc pattern=snow num-buffers=3 ! video/x-raw,format=NV12";

    fn bytes(pipeline: &gst::Pipeline) -> Vec<Vec<u8>> {
        let sink = pipeline.by_name("out").unwrap();
        let sink = sink.downcast::<gstreamer_app::AppSink>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let mut pictures = Vec::new();
        while let Ok(sample) = sink.pull_sample() {
            let info = gst_video::VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
            let frame =
                gst_video::VideoFrame::from_buffer_readable(sample.buffer_owned().unwrap(), &info);
            let frame = frame.unwrap();
            let mut picture = Vec::new();
            for plane in 0..2 {
                let stride = frame.plane_stride()[plane] as usize;
                let lines = frame.plane_data(plane as u32).unwrap().chunks(stride);
                let height = info.height() as usize / (plane + 1);
                for line in lines.take(height) {
                    picture.extend_from_slice(&line[..info.width() as usize]);
                }
            }
            pictures.push(picture);
        }
        pipeline.set_state(gst::State::Null).unwrap();
        pictures
    }

    #[test]
    fn makes_the_bytes_of_videoscale() {
        gst::init().unwrap();
        let Some(card) = Card::open().filter(|card| card.kernels.is_some()) else {
            eprintln!("skipped: no card that runs kernels");
            return;
        };
        let size = |width, height| Resolution { width, height };
        for (from, to) in [
            (size(1920, 1080), size(1280, 720)),
            (size(1920, 1080), size(960, 540)),
            (size(1920, 1080), size(640, 360)),
            (size(1920, 1080), size(1600, 900)),
            (size(1280, 720), size(1024, 576)),
            (size(3840, 2160), size(1920, 1080)),
        ] {
            let layout = format!("{SOURCE},width={},height={}", from.width, from.height);
            let result = format!("width={},height={}", to.width, to.height);
            let sink = "appsink name=out sync=false";
            let wanted = gst::parse::launch(&format!(
                "{layout} ! videoscale method=catrom ! video/x-raw,{result} ! {sink}"
            ));
            let wanted = bytes(&wanted.unwrap().downcast().unwrap());

            let pipeline = gst::parse::launch(&format!(
                "{layout} ! cudaupload name=up cudadownload name=down ! video/x-raw,{result} ! {sink}"
            ));
            let pipeline: gst::Pipeline = pipeline.unwrap().downcast().unwrap();
            card.attach(&pipeline);
            let scaler = card.scaler(from, to).unwrap();
            pipeline.add(&scaler).unwrap();
            pipeline.by_name("up").unwrap().link(&scaler).unwrap();
            scaler.link(&pipeline.by_name("down").unwrap()).unwrap();
            let scaled = bytes(&pipeline);

            assert_eq!(wanted.len(), 3, "{from:?}");
            assert!(scaled == wanted, "{from:?} to {to:?} differs");
        }
    }

    #[test]
    fn leaves_the_rest_to_the_processor() {
        gst::init().unwrap();
        let Some(card) = Card::open().filter(|card| card.kernels.is_some()) else {
            return;
        };
        let size = |width, height| Resolution { width, height };
        // Two weights for color, and borders.
        assert!(card.scaler(size(1280, 720), size(1920, 1080)).is_none());
        assert!(card.scaler(size(1920, 1080), size(720, 576)).is_none());
    }
}
