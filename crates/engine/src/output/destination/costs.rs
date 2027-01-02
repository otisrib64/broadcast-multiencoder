//! What a second of program costs on the fan-out thread.

use std::hint::black_box;

use super::*;
use crate::output::hevc_flv;
use crate::program::timeline::Stamp;
use crate::stopwatch::{cost, noise};

/// An Annex B picture of random bytes, which hold no start code of their own.
fn picture(bytes: usize, is_keyframe: bool) -> Vec<u8> {
    let mut noise = noise(bytes as u32);
    let mut unit = if is_keyframe {
        hevc_flv::tests::keyframe()
    } else {
        vec![0, 0, 0, 1, 0x02, 0x01]
    };
    unit.extend((0..bytes).map(|_| noise().max(1 << 24).to_be_bytes()[0]));
    unit
}

fn source(pipeline: &gst::Pipeline) -> gst_app::AppSrc {
    let source = gst_app::AppSrc::builder()
        .format(gst::Format::Time)
        .max_bytes(0)
        .build();
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .property("async", false)
        .build()
        .unwrap();
    pipeline.add_many([source.upcast_ref(), &sink]).unwrap();
    source.link(&sink).unwrap();
    source
}

fn inlets(
    pipeline: &gst::Pipeline,
    destinations: usize,
    tracks: usize,
    codec: VideoCodec,
    gate: Gate,
) -> Vec<Arc<Inlet>> {
    let inlet = |n: usize| {
        Arc::new(Inlet {
            id: format!("d{n}"),
            video: StreamKey::Video(0),
            audio: (0..tracks)
                .map(|t| StreamKey::Audio(n * tracks + t))
                .collect(),
            enhanced: (codec == VideoCodec::H265).then_some(codec),
            is_rebased: false,
            session: Mutex::new(Some(Session {
                video: source(pipeline),
                audio: (0..tracks).map(|_| source(pipeline)).collect(),
                ts: None,
                gate,
                origin_ns: None,
                enhanced_caps: None,
            })),
            state: Mutex::new(DestinationState::Streaming),
            bytes_finished_sessions: AtomicU64::new(0),
            bytes_this_session: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            dropped_units: AtomicU64::new(0),
            srt: Mutex::default(),
        })
    };
    (0..destinations).map(inlet).collect()
}

/// A second of media: 60 pictures, one of them a keyframe, and 47 frames of each audio track.
fn second(streams: usize, frame_bytes: usize, first_ms: i64) -> Vec<AccessUnit> {
    let unit = |stream, data: Vec<u8>, ms: i64, is_keyframe| AccessUnit {
        stream,
        caps: gst::Caps::new_empty_simple("video/x-test"),
        buffer: gst::Buffer::from_mut_slice(data),
        stamp: Stamp {
            pts: ms * 1_000_000,
            dts: ms * 1_000_000,
        },
        is_keyframe,
        ..crate::program::pipeline::empty_unit()
    };
    let mut units = Vec::new();
    for n in 0..60 {
        let ms = first_ms + n * 1000 / 60;
        let size = if n == 0 {
            12 * frame_bytes
        } else {
            frame_bytes
        };
        units.push(unit(StreamKey::Video(0), picture(size, n == 0), ms, n == 0));
        if n < 47 {
            let sound = |stream| unit(StreamKey::Audio(stream), vec![1; 512], ms, false);
            units.extend((0..streams).map(sound));
        }
    }
    units
}

#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_a_second_of_fanout() {
    gst::init().unwrap();
    let cases = [
        (4, 8, VideoCodec::H264),
        (32, 8, VideoCodec::H264),
        (4, 1, VideoCodec::H264),
        (4, 1, VideoCodec::H265),
        (32, 1, VideoCodec::H264),
        (32, 1, VideoCodec::H265),
    ];
    for (destinations, tracks, codec) in cases {
        for gate in [Gate::Open, Gate::AwaitingKeyframe] {
            let pipeline = gst::Pipeline::new();
            let inlets = inlets(&pipeline, destinations, tracks, codec, gate);
            pipeline.set_state(gst::State::Playing).unwrap();
            let mut units = second(destinations * tracks, 12_000, 0);
            if gate == Gate::AwaitingKeyframe {
                units.iter_mut().for_each(|unit| unit.is_keyframe = false);
            }
            let fanout = crate::output::fanout::Audience::new(
                inlets
                    .iter()
                    .map(|i| i.clone() as Arc<dyn UnitConsumer>)
                    .collect(),
            );
            let label = format!("{destinations} x {tracks} tracks, {codec:?}, {gate:?}");
            cost(&label, 3, || {
                for unit in &units {
                    fanout.deliver(&unit.as_if_new());
                }
            });
            pipeline.set_state(gst::State::Null).unwrap();
        }
    }
}

#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_one_h265_conversion() {
    for bytes in [12_000, 150_000] {
        let unit = picture(bytes, bytes > 100_000);
        cost(&format!("with_lengths, {bytes} bytes"), 300, || {
            black_box(hevc_flv::with_lengths(black_box(&unit)));
        });
        let mut copy = Vec::new();
        cost(&format!("plain copy, {bytes} bytes"), 300, || {
            copy = black_box(&unit).to_vec();
        });
    }
}
