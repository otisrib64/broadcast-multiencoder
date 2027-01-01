//! Package AV1 and H.265 for Enhanced RTMP inside FLV (Flash Video) tags.
//! FourCC is the four-character codec ID (`av01`, `hvc1`); AV1 carries encoded
//! data in Open Bitstream Units (OBUs).
//!
//! `flvmux` interleaves them under an H.264 (AVC) format declaration, and the
//! headers are rewritten on their way to the server. Only H.265 keeps the
//! composition time, which makes its header longer.

use std::sync::{Arc, OnceLock};

use anyhow::{bail, Context, Result};
use bme_core::VideoCodec;
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::output::hevc_flv;

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;

const TAG_VIDEO: u8 = 9;
const TAG_SCRIPT: u8 = 18;
/// Bytes of an FLV tag before its body.
const TAG_HEADER_LEN: usize = 11;
const VIDEO_HEADER_LEN: usize = 5;
const CODEC_ID_AVC: u8 = 7;
const IS_ENHANCED: u8 = 0x80;
const CODED_FRAMES: u8 = 1;
/// After the body, the length of the whole tag.
const TAG_LENGTH_LEN: usize = 4;
type FourCc = [u8; 4];
const AV1: FourCc = *b"av01";
const HEVC: FourCc = *b"hvc1";
/// `videocodecid` followed by the AMF0 number type marker (`0x00`, not a C terminator).
const CODEC_PROPERTY: &[u8] = b"videocodecid\0";

struct Obu<'a> {
    kind: u8,
    /// Header, size, and payload.
    whole: &'a [u8],
    payload: &'a [u8],
}

/// Unsigned LEB128 integer decoder (7 data bits per byte, MSB continuation flag).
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
    // Reduced still picture, timing info, and display delay move the level elsewhere.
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

/// Build the muxer format from a keyframe on the fan-out thread. An unreadable
/// buffer or missing codec header prevents this session from starting on that picture.
pub fn muxer_caps(keyframe: &gst::BufferRef, codec: VideoCodec) -> Result<gst::Caps> {
    let data = keyframe.map_readable().context("map keyframe")?;
    let record = match codec {
        VideoCodec::H265 => hevc_flv::configuration_record(&data),
        _ => configuration_record(&data),
    }
    .context("keyframe without a usable header")?;
    Ok(gst::Caps::builder("video/x-h264")
        .field("stream-format", "avc")
        .field("codec_data", gst::Buffer::from_mut_slice(record))
        .build())
}

/// Prepare one picture for FLV by removing the AV1 delimiter or prefixing H.265
/// units with lengths. Mapping or copying the buffer can fail.
pub fn muxer_buffer(unit: &gst::BufferRef, codec: VideoCodec) -> Result<gst::Buffer> {
    let data = unit.map_readable().context("map unit")?;
    if codec == VideoCodec::H265 {
        let mut sample = gst::Buffer::from_mut_slice(hevc_flv::with_lengths(&data));
        let flags = gst::BufferCopyFlags::FLAGS | gst::BufferCopyFlags::TIMESTAMPS;
        unit.copy_into(sample.make_mut(), flags, ..)
            .context("copy H.265 times")?;
        return Ok(sample);
    }
    let start = data.len() - without_delimiter(&data).len();
    drop(data);
    unit.copy_region(gst::BufferCopyFlags::all(), start..)
        .context("copy AV1 unit")
}

/// A picture in the form that the muxer takes. Keyframes also bring the format of the stream.
type Form = Result<(gst::Buffer, Option<gst::Caps>), String>;

/// The first destination that needs the converted picture makes it, and the others share it.
/// All of them would fail on the same picture, so they share the error too.
#[derive(Clone, Default)]
pub struct SharedForm(Arc<OnceLock<Form>>);

impl SharedForm {
    pub fn get(&self, unit: &gst::BufferRef, is_keyframe: bool, codec: VideoCodec) -> &Form {
        self.0.get_or_init(|| {
            let convert = || {
                let caps = is_keyframe.then(|| muxer_caps(unit, codec)).transpose()?;
                Ok((muxer_buffer(unit, codec)?, caps))
            };
            convert().map_err(|err: anyhow::Error| format!("{err:#}"))
        })
    }
}

/// Turns the AVC header of one FLV tag into that of `codec`. Other tags pass untouched.
fn rewrite_tag(tag: &mut Vec<u8>, codec: FourCc) {
    match tag.first() {
        Some(&TAG_VIDEO) => rewrite_video(tag, codec),
        Some(&TAG_SCRIPT) => {
            let property = tag
                .windows(CODEC_PROPERTY.len())
                .position(|window| window == CODEC_PROPERTY);
            let value = property.map(|at| at + CODEC_PROPERTY.len());
            if let Some(value) = value.and_then(|at| tag.get_mut(at..at + 8)) {
                // AMF0's only numeric type is big-endian IEEE 754 `f64`.
                value.copy_from_slice(&f64::from(u32::from_be_bytes(codec)).to_be_bytes());
            }
        }
        _ => {}
    }
}

fn rewrite_video(tag: &mut Vec<u8>, codec: FourCc) {
    let body = TAG_HEADER_LEN..TAG_HEADER_LEN + VIDEO_HEADER_LEN;
    let Some(&[kinds, packet_type, ref composition_time @ ..]) = tag.get(body.clone()) else {
        return;
    };
    if kinds & 0x0f != CODEC_ID_AVC {
        return;
    }
    // Enhanced RTMP packet types match legacy AVC: 0 = sequence start, 1 = coded frames, 2 = sequence end.
    // `0x70` preserves the lower 3 bits of the FLV frame type (keyframe = 1, inter = 2).
    let mut header = vec![IS_ENHANCED | (kinds & 0x70) | packet_type];
    header.extend_from_slice(&codec);
    if codec == HEVC && packet_type == CODED_FRAMES {
        header.extend_from_slice(composition_time);
    }
    let added = header.len() - VIDEO_HEADER_LEN;
    tag.splice(body, header);
    if added > 0 {
        let body_len = tag.len() - TAG_HEADER_LEN - TAG_LENGTH_LEN;
        tag[1..4].copy_from_slice(&(body_len as u32).to_be_bytes()[1..]);
        let end = tag.len() - TAG_LENGTH_LEN;
        tag[end..].copy_from_slice(&(end as u32).to_be_bytes());
    }
}

fn rewritten(buffer: &gst::Buffer, codec: FourCc) -> Option<gst::Buffer> {
    // Assumes one FLV tag per buffer, as `flvmux` emits in streamable mode.
    let mapped = buffer.map_readable().ok()?;
    if !matches!(mapped.first(), Some(&TAG_VIDEO | &TAG_SCRIPT)) {
        return Some(buffer.clone());
    }
    let mut tag = mapped.to_vec();
    rewrite_tag(&mut tag, codec);
    let mut changed = gst::Buffer::from_mut_slice(tag);
    let kept = gst::BufferCopyFlags::FLAGS | gst::BufferCopyFlags::TIMESTAMPS;
    buffer.copy_into(changed.get_mut()?, kept, ..).ok()?;
    Some(changed)
}

/// The sink sends the opening tags from the caps, not from the buffers.
fn rewritten_caps(caps: &gst::CapsRef, codec: FourCc) -> Option<gst::Caps> {
    let headers = caps.structure(0)?.get::<gst::Array>("streamheader").ok()?;
    let headers = headers
        .iter()
        .map(|value| Some(rewritten(&value.get::<gst::Buffer>().ok()?, codec)?.to_send_value()))
        .collect::<Option<Vec<_>>>()?;
    let mut caps = caps.to_owned();
    caps.make_mut()
        .set("streamheader", gst::Array::from_values(headers));
    Some(caps)
}

/// Install a streaming probe before playback to rewrite video and metadata tags.
/// Reject H.264 or a muxer without an output pad.
pub fn announce(mux: &gst::Element, codec: VideoCodec) -> Result<()> {
    let codec = match codec {
        VideoCodec::Av1 => AV1,
        VideoCodec::H265 => HEVC,
        VideoCodec::H264 => bail!("H.264 needs no Enhanced RTMP"),
    };
    let pad = mux.static_pad("src").context("flvmux src")?;
    // Lists carry the tags that open and close the video.
    let kinds = gst::PadProbeType::BUFFER
        | gst::PadProbeType::BUFFER_LIST
        | gst::PadProbeType::EVENT_DOWNSTREAM;
    pad.add_probe(kinds, move |_, info| {
        match &mut info.data {
            Some(gst::PadProbeData::Buffer(buffer)) => {
                if let Some(changed) = rewritten(buffer, codec) {
                    *buffer = changed;
                }
            }
            Some(gst::PadProbeData::BufferList(list)) => {
                if let Some(changed) = list.iter_owned().map(|b| rewritten(&b, codec)).collect() {
                    *list = changed;
                }
            }
            Some(gst::PadProbeData::Event(event)) => {
                let caps = match event.view() {
                    gst::EventView::Caps(event) => rewritten_caps(event.caps(), codec),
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
    fn converts_a_picture_once_for_all_destinations() {
        gst::init().unwrap();
        let keyframe = gst::Buffer::from_slice(hevc_flv::tests::keyframe());
        let form = SharedForm::default();
        let convert = |form: &SharedForm| form.get(&keyframe, true, VideoCodec::H265).clone();
        let (first, caps) = convert(&form).unwrap();
        let (second, _) = convert(&form.clone()).unwrap();
        assert_eq!(first.as_ptr(), second.as_ptr());
        let alone = muxer_buffer(&keyframe, VideoCodec::H265).unwrap();
        assert_eq!(
            first.map_readable().unwrap().as_slice(),
            alone.map_readable().unwrap().as_slice()
        );
        assert!(caps.is_some_and(|c| c == muxer_caps(&keyframe, VideoCodec::H265).unwrap()));
        let broken = gst::Buffer::from_slice([0u8; 4]);
        let refused = SharedForm::default();
        assert!(refused.get(&broken, true, VideoCodec::H265).is_err());
    }

    #[test]
    fn shares_untouched_audio_tags() {
        gst::init().unwrap();
        let input = gst::Buffer::from_slice([8u8; 16]);
        let passed = rewritten(&input, HEVC).unwrap();
        assert_eq!(input.as_ptr(), passed.as_ptr());
    }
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

    const FILE_HEADER_LEN: usize = 13;

    /// Splits what the muxer wrote into (type, body) tags, and checks the length after each.
    fn tags(mut data: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut found = Vec::new();
        while data.len() > TAG_HEADER_LEN {
            let size = u32::from_be_bytes([0, data[1], data[2], data[3]]) as usize;
            let end = TAG_HEADER_LEN + size;
            found.push((data[0], data[TAG_HEADER_LEN..end].to_vec()));
            assert_eq!(data[end..end + 4], (end as u32).to_be_bytes());
            data = &data[end + 4..];
        }
        found
    }

    /// Everything the muxer wrote after two units, from its buffers and from its caps.
    fn mux_two(units: [&[u8]; 2], codec: VideoCodec, composition_ms: u64) -> (Vec<u8>, Vec<u8>) {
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
        announce(&mux, codec).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();

        let caps = muxer_caps(&gst::Buffer::from_slice(units[0].to_vec()), codec).unwrap();
        for (index, unit) in units.into_iter().enumerate() {
            let mut timed = gst::Buffer::from_slice(unit.to_vec());
            let writable = timed.make_mut();
            let dts = 20 * index as u64;
            writable.set_pts(gst::ClockTime::from_mseconds(dts + composition_ms));
            writable.set_dts(gst::ClockTime::from_mseconds(dts));
            if index > 0 {
                writable.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
            let buffer = muxer_buffer(&timed, codec).unwrap();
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
                    let header = h.get::<gst::Buffer>().unwrap();
                    let bytes = header.map_readable().unwrap().to_vec();
                    bytes
                })
                .collect();
        }
        pipeline.set_state(gst::State::Null).unwrap();
        (stream, opening)
    }

    fn check_opening(outputs: [&[u8]; 2], fourcc: FourCc, record: &[u8]) {
        let sequence_start = [&[0x90][..], &fourcc, record].concat();
        for data in outputs {
            let tags = tags(&data[FILE_HEADER_LEN..]);
            let video = tags.iter().find(|(kind, _)| *kind == TAG_VIDEO).unwrap();
            assert_eq!(video.1, sequence_start);
            let script = &tags.iter().find(|(kind, _)| *kind == TAG_SCRIPT).unwrap().1;
            let at = script
                .windows(CODEC_PROPERTY.len())
                .position(|w| w == CODEC_PROPERTY)
                .unwrap();
            let codec = &script[at + CODEC_PROPERTY.len()..][..8];
            assert_eq!(codec, f64::from(u32::from_be_bytes(fourcc)).to_be_bytes());
        }
    }

    fn frames(stream: &[u8]) -> Vec<Vec<u8>> {
        tags(&stream[FILE_HEADER_LEN..])
            .into_iter()
            .filter(|(kind, body)| *kind == TAG_VIDEO && body[0] & 0x0f == CODED_FRAMES)
            .map(|(_, body)| body)
            .collect()
    }

    #[test]
    fn muxes_av1_as_enhanced_flv() {
        let (stream, opening) = mux_two([&KEYFRAME, &DELTA], VideoCodec::Av1, 0);
        let record = configuration_record(&KEYFRAME).unwrap();
        check_opening([&stream, &opening], AV1, &record);
        let frames = frames(&stream);
        assert_eq!(frames[0], [&[0x91][..], &AV1, &KEYFRAME[2..]].concat());
        assert_eq!(frames[1], [&[0xa1][..], &AV1, &DELTA[2..]].concat());
    }

    #[test]
    fn muxes_h265_with_its_composition_time() {
        let keyframe = hevc_flv::tests::keyframe();
        let delta = [0, 0, 0, 1, 0x02, 0x01, 0xd0, 0x80];
        let (stream, opening) = mux_two([&keyframe, &delta], VideoCodec::H265, 33);
        let record = hevc_flv::configuration_record(&keyframe).unwrap();
        check_opening([&stream, &opening], HEVC, &record);
        let frames = frames(&stream);
        let picture = hevc_flv::with_lengths(&keyframe);
        assert_eq!(
            frames[0],
            [&[0x91][..], &HEVC, &[0, 0, 33], &picture].concat()
        );
        assert_eq!(
            frames[1],
            [&[0xa1][..], &HEVC, &[0, 0, 33, 0, 0, 0, 4], &delta[4..]].concat()
        );
    }
}
