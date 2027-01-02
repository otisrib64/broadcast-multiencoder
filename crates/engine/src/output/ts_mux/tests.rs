//! The reference is GStreamer's own muxer, fed with the same units.

use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use super::*;
use crate::stopwatch::noise;

struct Unit {
    stream: usize,
    stamp: Stamp,
    is_keyframe: bool,
    buffer: gst::Buffer,
}

fn sound_caps() -> gst::Caps {
    gst::Caps::builder("audio/mpeg")
        .field("mpegversion", 4i32)
        .field("stream-format", "raw")
        .field("framed", true)
        .field("rate", 48_000i32)
        .field("channels", 2i32)
        .field("codec_data", gst::Buffer::from_slice([0x11u8, 0x90]))
        .build()
}

fn picture_caps(codec: VideoCodec) -> gst::Caps {
    let media = match codec {
        VideoCodec::H264 => "video/x-h264",
        _ => "video/x-h265",
    };
    gst::Caps::builder(media)
        .field("stream-format", "byte-stream")
        .field("alignment", "au")
        .build()
}

/// What `mpegtsmux` makes of the units, as `srt` destinations used it before this module.
fn reference(codec: VideoCodec, tracks: usize, units: &[Unit]) -> Vec<u8> {
    let pipeline = gst::Pipeline::new();
    let mux = gst::ElementFactory::make("mpegtsmux")
        .property("alignment", 7i32)
        .property("pcr-interval", 1800u32)
        .build()
        .unwrap();
    let sink = gst_app::AppSink::builder().sync(false).build();
    pipeline.add_many([&mux, sink.upcast_ref()]).unwrap();
    mux.link(&sink).unwrap();
    let sources: Vec<_> = (0..=tracks)
        .map(|stream| {
            let caps = if stream == 0 {
                picture_caps(codec)
            } else {
                sound_caps()
            };
            let source = gst_app::AppSrc::builder()
                .caps(&caps)
                .format(gst::Format::Time)
                .max_bytes(0)
                .build();
            // These pictures are noise, which a video parser would refuse. Without `aacparse` the
            // muxer writes the frame headers itself.
            let parser = (stream > 0).then(|| gst::ElementFactory::make("aacparse").build().ok());
            let parser = parser
                .flatten()
                .unwrap_or_else(|| gst::ElementFactory::make("identity").build().unwrap());
            pipeline.add_many([source.upcast_ref(), &parser]).unwrap();
            source.link(&parser).unwrap();
            let pad = format!("sink_{}", usize::from(VIDEO_PID) + stream);
            parser.link_pads(Some("src"), &mux, Some(&pad)).unwrap();
            source
        })
        .collect();
    pipeline.set_state(gst::State::Playing).unwrap();
    for unit in units {
        let mut buffer = unit.buffer.copy();
        let writable = buffer.get_mut().unwrap();
        writable.set_pts(gst::ClockTime::from_nseconds(unit.stamp.pts as u64));
        writable.set_dts(gst::ClockTime::from_nseconds(unit.stamp.dts as u64));
        if !unit.is_keyframe {
            writable.set_flags(gst::BufferFlags::DELTA_UNIT);
        }
        sources[unit.stream].push_buffer(buffer).unwrap();
    }
    for source in &sources {
        source.end_of_stream().unwrap();
    }
    let mut bytes = Vec::new();
    while let Ok(sample) = sink.pull_sample() {
        let buffer = sample.buffer().unwrap();
        assert_eq!(buffer.size(), MESSAGE);
        bytes.extend_from_slice(&buffer.map_readable().unwrap());
    }
    pipeline.set_state(gst::State::Null).unwrap();
    bytes
}

fn muxed(codec: VideoCodec, tracks: usize, units: &[Unit]) -> Vec<u8> {
    let mut mux = TsMux::new(codec, tracks).unwrap();
    let (picture, sound) = (picture_caps(codec), sound_caps());
    let mut bytes = Vec::new();
    let mut keep = |messages: Option<gst::Buffer>| {
        if let Some(messages) = messages {
            assert_eq!(messages.size() % MESSAGE, 0);
            bytes.extend_from_slice(&messages.map_readable().unwrap());
        }
    };
    for unit in units {
        let caps = if unit.stream == 0 { &picture } else { &sound };
        keep(
            mux.push(
                unit.stream,
                &unit.buffer,
                caps,
                unit.stamp,
                unit.is_keyframe,
            )
            .unwrap(),
        );
    }
    keep(mux.finish().unwrap());
    bytes
}

/// Pictures of every size, with and without reordering, and sound in real time. `gap_at` leaves a
/// hole of half a second, as a longer delay does.
fn program(seed: u32, tracks: usize, period_ns: i64, pictures: i64, gap_at: i64) -> Vec<Unit> {
    let mut noise = noise(seed);
    let mut units = Vec::new();
    let mut data = |bytes: usize| {
        let bytes: Vec<u8> = (0..bytes).map(|_| noise() as u8).collect();
        gst::Buffer::from_slice(bytes)
    };
    let origin = 1_000_000_000;
    for n in 0..pictures {
        let late = if n >= gap_at { 500_000_000 } else { 0 };
        let dts = origin + late + n * period_ns;
        let bytes = match n % 30 {
            0 => 70_000 + n as usize,
            // Around every length at which the last packet changes shape.
            _ => 1 + (n as usize * 37) % 800,
        };
        units.push(Unit {
            stream: 0,
            stamp: Stamp {
                pts: dts + (n % 3) * 16_683_333,
                dts,
            },
            is_keyframe: n % 30 == 0,
            buffer: data(bytes),
        });
    }
    let until = units.last().map_or(0, |unit| unit.stamp.dts);
    for stream in 1..=tracks {
        for n in 0.. {
            let at = origin + n * 1_024_000_000 / 48;
            if at > until {
                break;
            }
            units.push(Unit {
                stream,
                stamp: Stamp { pts: at, dts: at },
                is_keyframe: true,
                buffer: data(6 + (n as usize * 13 + stream) % 700),
            });
        }
    }
    units.sort_by_key(|unit| unit.stamp.dts);
    units
}

fn assert_same_packets(expected: &[u8], actual: &[u8]) {
    let differs = expected
        .chunks(PACKET)
        .zip(actual.chunks(PACKET))
        .position(|(a, b)| a != b);
    if let Some(n) = differs {
        let at = n * PACKET..(n + 1) * PACKET;
        panic!(
            "packet {n}\nexpected {:02x?}\nactual   {:02x?}",
            &expected[at.clone()],
            &actual[at]
        );
    }
    assert_eq!(expected.len(), actual.len());
}

#[test]
fn writes_the_same_packets_as_the_reference_muxer() {
    gst::init().unwrap();
    // At 50 pictures a second a clock or table is due exactly with a picture.
    for (codec, tracks, period_ns) in [
        (VideoCodec::H264, 1, 16_683_333),
        (VideoCodec::H264, 8, 16_683_333),
        (VideoCodec::H265, 2, 20_000_000),
    ] {
        let units = program(7, tracks, period_ns, 900, 400);
        let expected = reference(codec, tracks, &units);
        assert!(expected.len() > 900 * PACKET);
        assert_same_packets(&expected, &muxed(codec, tracks, &units));
    }
}

#[test]
fn refuses_more_tracks_than_the_map_can_describe() {
    let largest = (0..250).take_while(|&n| pmt(VideoCodec::H264, n).is_ok());
    let map = pmt(VideoCodec::H264, largest.last().unwrap()).unwrap();
    assert!((1_020..=1_024).contains(&map.len()), "{}", map.len());
}
