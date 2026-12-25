//! AV1 in FLV (Enhanced RTMP), which GStreamer's FLV muxers do not write.
//!
//! The enhanced video header is exactly as long as the classic AVC one, so `flvmux` interleaves
//! AV1 under AVC caps and the headers are rewritten in place on their way to the server.

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;

const TAG_VIDEO: u8 = 9;
const TAG_SCRIPT: u8 = 18;
/// Bytes of an FLV tag before its body.
const TAG_HEADER_LEN: usize = 11;
const VIDEO_HEADER_LEN: usize = 5;
const CODEC_ID_AVC: u8 = 7;
const IS_ENHANCED: u8 = 0x80;
const FOURCC: &[u8; 4] = b"av01";
/// The metadata property, followed by the AMF marker of a number.
const CODEC_PROPERTY: &[u8] = b"videocodecid\0";

struct Obu<'a> {
    kind: u8,
    /// Header, size, and payload.
    whole: &'a [u8],
    payload: &'a [u8],
}

fn leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0;
    for (index, byte) in data.iter().take(4).enumerate() {
        value |= usize::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

fn first_obu(data: &[u8]) -> Option<Obu<'_>> {
    let header = *data.first()?;
    let (has_extension, has_size) = (header & 0b100 != 0, header & 0b010 != 0);
    let start = 1 + usize::from(has_extension);
    let (size, size_len) = if has_size {
        leb128(data.get(start..)?)?
    } else {
        (data.len().checked_sub(start)?, 0)
    };
    let payload_at = start + size_len;
    Some(Obu {
        kind: (header >> 3) & 0b1111,
        whole: data.get(..payload_at + size)?,
        payload: data.get(payload_at..payload_at + size)?,
    })
}

/// FLV carries a temporal unit without its delimiter.
fn without_delimiter(unit: &[u8]) -> &[u8] {
    match first_obu(unit) {
        Some(obu) if obu.kind == OBU_TEMPORAL_DELIMITER => &unit[obu.whole.len()..],
        _ => unit,
    }
}

fn sequence_header(unit: &[u8]) -> Option<Obu<'_>> {
    let mut rest = unit;
    while let Some(obu) = first_obu(rest) {
        if obu.kind == OBU_SEQUENCE_HEADER {
            return Some(obu);
        }
        rest = &rest[obu.whole.len()..];
    }
    None
}

/// The AV1CodecConfigurationRecord of an 8-bit 4:2:0 stream, the only kind this engine encodes.
fn configuration_record(keyframe: &[u8]) -> Option<Vec<u8>> {
    const VERSION_1: u8 = 0x81;
    const CHROMA_420: u8 = 0b0000_1100;
    /// Reduced still picture, timing info, and display delay move the level elsewhere.
    const OPTIONAL_FIELDS: u32 = 0b0000_1110 << 24;
    const HIGHEST_LEVEL_WITHOUT_TIER: u32 = 7;

    let header = sequence_header(keyframe)?;
    let bits = u32::from_be_bytes(header.payload.get(..4)?.try_into().ok()?);
    if bits & OPTIONAL_FIELDS != 0 {
        return None;
    }
    let profile = bits >> 29;
    let level = (bits >> 3) & 0b1_1111;
    let is_high_tier = level > HIGHEST_LEVEL_WITHOUT_TIER && bits & 0b100 != 0;
    let mut record = vec![
        VERSION_1,
        (profile << 5 | level) as u8,
        u8::from(is_high_tier) << 7 | CHROMA_420,
        0,
    ];
    record.extend_from_slice(header.whole);
    Some(record)
}

/// What to declare to `flvmux`, read from a keyframe.
pub fn muxer_caps(keyframe: &gst::BufferRef) -> Result<gst::Caps> {
    let data = keyframe.map_readable().context("map AV1 keyframe")?;
    let record = configuration_record(&data).context("AV1 keyframe without a usable header")?;
    Ok(gst::Caps::builder("video/x-h264")
        .field("stream-format", "avc")
        .field("codec_data", gst::Buffer::from_mut_slice(record))
        .build())
}

pub fn muxer_buffer(unit: &gst::BufferRef) -> Result<gst::Buffer> {
    let start = {
        let data = unit.map_readable().context("map AV1 unit")?;
        data.len() - without_delimiter(&data).len()
    };
    unit.copy_region(gst::BufferCopyFlags::all(), start..)
        .context("copy AV1 unit")
}

/// Turns the AVC header of one FLV tag into the AV1 one. Other tags pass untouched.
fn rewrite_tag(tag: &mut [u8]) {
    match tag.first() {
        Some(&TAG_VIDEO) => {
            let Some(header) = tag.get_mut(TAG_HEADER_LEN..TAG_HEADER_LEN + VIDEO_HEADER_LEN)
            else {
                return;
            };
            if header[0] & 0x0f != CODEC_ID_AVC {
                return;
            }
            // Sequence start, coded frames, and sequence end are 0, 1, and 2 in both.
            let (frame_type, packet_type) = (header[0] & 0x70, header[1]);
            header[0] = IS_ENHANCED | frame_type | packet_type;
            header[1..].copy_from_slice(FOURCC);
        }
        Some(&TAG_SCRIPT) => {
            let property = tag
                .windows(CODEC_PROPERTY.len())
                .position(|window| window == CODEC_PROPERTY);
            let value = property.map(|at| at + CODEC_PROPERTY.len());
            if let Some(value) = value.and_then(|at| tag.get_mut(at..at + 8)) {
                value.copy_from_slice(&f64::from(u32::from_be_bytes(*FOURCC)).to_be_bytes());
            }
        }
        _ => {}
    }
}

fn rewritten(buffer: &gst::Buffer) -> Option<gst::Buffer> {
    let mut copy = buffer.copy_deep().ok()?;
    rewrite_tag(copy.get_mut()?.map_writable().ok()?.as_mut_slice());
    Some(copy)
}

/// The sink sends the opening tags from the caps, not from the buffers.
fn rewritten_caps(caps: &gst::CapsRef) -> Option<gst::Caps> {
    let headers = caps.structure(0)?.get::<gst::Array>("streamheader").ok()?;
    let headers = headers
        .iter()
        .map(|value| Some(rewritten(&value.get::<gst::Buffer>().ok()?)?.to_send_value()))
        .collect::<Option<Vec<_>>>()?;
    let mut caps = caps.to_owned();
    caps.make_mut()
        .set("streamheader", gst::Array::from_values(headers));
    Some(caps)
}

/// Makes everything that leaves `mux` say AV1.
pub fn announce_av1(mux: &gst::Element) -> Result<()> {
    let pad = mux.static_pad("src").context("flvmux src")?;
    // Lists carry the tags that open and close the video.
    let kinds = gst::PadProbeType::BUFFER
        | gst::PadProbeType::BUFFER_LIST
        | gst::PadProbeType::EVENT_DOWNSTREAM;
    pad.add_probe(kinds, |_, info| {
        match &mut info.data {
            Some(gst::PadProbeData::Buffer(buffer)) => {
                if let Some(changed) = rewritten(buffer) {
                    *buffer = changed;
                }
            }
            Some(gst::PadProbeData::BufferList(list)) => {
                if let Some(changed) = list.iter_owned().map(|b| rewritten(&b)).collect() {
                    *list = changed;
                }
            }
            Some(gst::PadProbeData::Event(event)) => {
                let caps = match event.view() {
                    gst::EventView::Caps(event) => rewritten_caps(event.caps()),
                    _ => None,
                };
                if let Some(caps) = caps {
                    *event = gst::event::Caps::builder(&caps)
                        .seqnum(event.seqnum())
                        .build();
                }
            }
            _ => {}
        }
        gst::PadProbeReturn::Ok
    })
    .context("watch flvmux")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer_app as gst_app;

    /// The start of a 1080p59.94 keyframe from an RTX 4070 Ti: delimiter, sequence header, frame.
    const KEYFRAME: [u8; 24] = [
        0x12, 0x00, 0x0a, 0x0e, 0x00, 0x00, 0x00, 0x4a, 0xab, 0xbf, 0xc3, 0x70, 0x08, 0x66, 0x40,
        0x40, 0x40, 0x41, 0x32, 0x04, 0x10, 0x01, 0x00, 0x1f,
    ];
    const DELTA: [u8; 6] = [0x12, 0x00, 0x32, 0x02, 0x30, 0x01];

    #[test]
    fn describes_the_stream_from_its_sequence_header() {
        let record = configuration_record(&KEYFRAME).unwrap();
        // Main profile, level 4.1, main tier, 8-bit 4:2:0.
        assert_eq!(record[..4], [0x81, 0x09, 0x0c, 0x00]);
        assert_eq!(record[4..], KEYFRAME[2..18]);
    }

    #[test]
    fn refuses_a_unit_that_does_not_describe_the_stream() {
        for broken in [
            &DELTA[..],
            &KEYFRAME[..9],
            &[],
            &[0x0a, 0xff, 0xff, 0xff, 0xff],
        ] {
            assert!(configuration_record(broken).is_none(), "{broken:02x?}");
        }
        let mut with_timing = KEYFRAME;
        with_timing[4] = 0b0000_0100;
        assert!(configuration_record(&with_timing).is_none());
    }

    #[test]
    fn removes_only_the_delimiter() {
        assert_eq!(without_delimiter(&DELTA), &DELTA[2..]);
        assert_eq!(without_delimiter(&DELTA[2..]), &DELTA[2..]);
    }

    /// Splits what the muxer wrote into (type, body) tags.
    fn tags(mut data: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut found = Vec::new();
        while data.len() > TAG_HEADER_LEN {
            let size = u32::from_be_bytes([0, data[1], data[2], data[3]]) as usize;
            let end = TAG_HEADER_LEN + size;
            found.push((data[0], data[TAG_HEADER_LEN..end].to_vec()));
            data = &data[end + 4..];
        }
        found
    }

    #[test]
    fn muxes_av1_as_enhanced_flv() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let source = gst_app::AppSrc::builder().format(gst::Format::Time).build();
        let mux = gst::ElementFactory::make("flvmux")
            .property("streamable", true)
            .build()
            .unwrap();
        let sink = gst_app::AppSink::builder().sync(false).build();
        pipeline
            .add_many([source.upcast_ref(), &mux, sink.upcast_ref()])
            .unwrap();
        source.link_pads(Some("src"), &mux, Some("video")).unwrap();
        mux.link(&sink).unwrap();
        announce_av1(&mux).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();

        let caps = muxer_caps(&gst::Buffer::from_slice(KEYFRAME)).unwrap();
        for (index, unit) in [&KEYFRAME[..], &DELTA[..]].into_iter().enumerate() {
            let mut buffer = muxer_buffer(&gst::Buffer::from_slice(unit.to_vec())).unwrap();
            let writable = buffer.make_mut();
            writable.set_pts(gst::ClockTime::from_mseconds(20 * index as u64));
            writable.set_dts(gst::ClockTime::from_mseconds(20 * index as u64));
            if index > 0 {
                writable.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
            let sample = gst::Sample::builder().buffer(&buffer).caps(&caps).build();
            source.push_sample(&sample).unwrap();
        }
        source.end_of_stream().unwrap();

        let (mut stream, mut opening) = (Vec::new(), Vec::new());
        while let Ok(sample) = sink.pull_sample() {
            stream.extend_from_slice(&sample.buffer().unwrap().map_readable().unwrap());
            let headers = sample.caps().unwrap().structure(0).unwrap();
            let headers = headers.get::<gst::Array>("streamheader").unwrap();
            opening = headers
                .iter()
                .flat_map(|h| {
                    h.get::<gst::Buffer>()
                        .unwrap()
                        .map_readable()
                        .unwrap()
                        .to_vec()
                })
                .collect();
        }
        pipeline.set_state(gst::State::Null).unwrap();

        const FILE_HEADER_LEN: usize = 13;
        let record = configuration_record(&KEYFRAME).unwrap();
        let sequence_start = [&[0x90][..], FOURCC, &record].concat();
        for (which, data) in [("buffers", &stream), ("caps", &opening)] {
            let tags = tags(&data[FILE_HEADER_LEN..]);
            let video: Vec<_> = tags.iter().filter(|(kind, _)| *kind == TAG_VIDEO).collect();
            assert_eq!(video[0].1, sequence_start, "{which}");
            let script = &tags.iter().find(|(kind, _)| *kind == TAG_SCRIPT).unwrap().1;
            let at = script
                .windows(CODEC_PROPERTY.len())
                .position(|w| w == CODEC_PROPERTY)
                .unwrap();
            let codec = &script[at + CODEC_PROPERTY.len()..][..8];
            assert_eq!(codec, 1_635_135_537f64.to_be_bytes());
        }
        let frames: Vec<_> = tags(&stream[FILE_HEADER_LEN..])
            .into_iter()
            .filter(|(kind, body)| *kind == TAG_VIDEO && body[0] & 0x0f == 1)
            .map(|(_, body)| body)
            .collect();
        assert_eq!(frames[0], [&[0x91][..], FOURCC, &KEYFRAME[2..]].concat());
        assert_eq!(frames[1], [&[0xa1][..], FOURCC, &DELTA[2..]].concat());
    }
}
