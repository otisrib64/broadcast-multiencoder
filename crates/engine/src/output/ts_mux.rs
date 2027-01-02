//! MPEG transport stream for one SRT destination.
//!
//! Writes the same bytes as GStreamer's `mpegtsmux` with `alignment=7`, `pcr-interval=1800` and no
//! fixed bitrate, which the tests compare packet by packet. That element needs a thread, a queue
//! and a parser for each elementary stream, and wakes them for every unit. Here the units are
//! copied into packets where they arrive, and only whole SRT messages go to the sending thread.
//!
//! Terms: a packet has 188 bytes. A packetized elementary stream (PES) packet is one coded unit
//! with its times. The program association and map tables (PAT, PMT) tell a receiver what is
//! inside. The program clock reference (PCR) is the sender's clock.

use std::collections::VecDeque;

use anyhow::{bail, Context, Result};
use bme_core::VideoCodec;
use gstreamer as gst;

use crate::program::timeline::Stamp;

const PACKET: usize = 188;
const PAYLOAD: usize = PACKET - 4;
/// Seven packets (1316 bytes) fit an SRT message, and that an Ethernet frame.
pub const MESSAGE: usize = 7 * PACKET;

const PMT_PID: u16 = 0x20;
/// Video uses PID 256; audio tracks take ascending PIDs after it.
pub const VIDEO_PID: u16 = 256;
const VIDEO_STREAM_ID: u8 = 0xe0;
const AUDIO_STREAM_ID: u8 = 0xc0;

/// Added to every time, in 90 kHz ticks: one hour.
const EPOCH: u64 = 90_000 * 3_600;
/// The clock runs this far behind the decoding times, 125 ms, to leave a receiver time to buffer.
const PCR_LEAD: u64 = 90_000 / 8;
/// At most this often, 20 ms, and only with a picture.
const PCR_INTERVAL: u64 = 1_800;
/// PAT and PMT, 100 ms.
const TABLE_INTERVAL: u64 = 9_000;

/// A unit that waits until every other stream has one, so that they leave in order of decoding.
struct Waiting {
    pts: u64,
    dts: u64,
    is_random_access: bool,
    /// Header of an AAC frame. Pictures have none.
    adts: Option<[u8; 7]>,
    buffer: gst::Buffer,
}

struct Stream {
    pid: u16,
    id: u8,
    /// Continuity counter of the last packet with a payload.
    counter: u8,
    waiting: VecDeque<Waiting>,
    /// The sound format, and the frame header that it asks for.
    format: Option<(gst::Caps, [u8; 7])>,
}

struct Table {
    pid: u16,
    counter: u8,
    section: Vec<u8>,
    due: Option<u64>,
}

/// One destination's muxer. Streams are numbered from zero: the picture, then the audio tracks.
pub struct TsMux {
    streams: Vec<Stream>,
    tables: [Table; 2],
    pcr_due: Option<u64>,
    /// Packets that do not fill a message yet.
    packets: Vec<u8>,
    /// Decoding time of the last picture written, or of the first sound until there is one.
    at_ns: Option<u64>,
    /// Bytes of all waiting units.
    held_bytes: u64,
}

impl TsMux {
    pub fn new(codec: VideoCodec, audio_tracks: usize) -> Result<Self> {
        let stream = |index: usize| Stream {
            pid: VIDEO_PID + index as u16,
            id: if index == 0 {
                VIDEO_STREAM_ID
            } else {
                AUDIO_STREAM_ID
            },
            counter: 0,
            waiting: VecDeque::new(),
            format: None,
        };
        let table = |pid, section| Table {
            pid,
            counter: 0,
            section,
            due: None,
        };
        Ok(Self {
            streams: (0..=audio_tracks).map(stream).collect(),
            tables: [table(0, pat()), table(PMT_PID, pmt(codec, audio_tracks)?)],
            pcr_due: None,
            packets: Vec::with_capacity(2 * MESSAGE),
            at_ns: None,
            held_bytes: 0,
        })
    }

    /// The tables travel in the caps as well: the sink sends them first to every new receiver.
    pub fn caps(&self) -> gst::Caps {
        let mut packets = Vec::new();
        for table in &self.tables {
            write_section(
                &mut packets,
                table.pid,
                &mut table.counter.clone(),
                &table.section,
            );
        }
        let header = packets
            .chunks(PACKET)
            .map(|packet| gst::Buffer::from_slice(packet.to_vec()));
        gst::Caps::builder("video/mpegts")
            .field("systemstream", true)
            .field("packetsize", PACKET as i32)
            .field("streamheader", gst::Array::new(header))
            .build()
    }

    /// Takes one unit and returns the messages that are now complete. Never waits: it is called on
    /// the fan-out thread.
    pub fn push(
        &mut self,
        stream: usize,
        buffer: &gst::Buffer,
        caps: &gst::Caps,
        stamp: Stamp,
        is_keyframe: bool,
    ) -> Result<Option<gst::Buffer>> {
        let (pts, dts) = (u64::try_from(stamp.pts)?, u64::try_from(stamp.dts)?);
        let size = buffer.size();
        let adts = match stream {
            0 => None,
            _ => Some(self.streams[stream].frame_header(caps, size)?),
        };
        self.held_bytes += size as u64;
        self.streams[stream].waiting.push_back(Waiting {
            pts,
            dts,
            is_random_access: stream == 0 && is_keyframe,
            adts,
            buffer: buffer.clone(),
        });
        while self.streams.iter().all(|s| !s.waiting.is_empty()) {
            self.write_next()?;
        }
        Ok(self.take_messages())
    }

    /// Everything that still waits, filled up to a whole message, for a clean end of stream.
    pub fn finish(&mut self) -> Result<Option<gst::Buffer>> {
        while self.streams.iter().any(|s| !s.waiting.is_empty()) {
            self.write_next()?;
        }
        while !self.packets.len().is_multiple_of(MESSAGE) {
            let end = self.packets.len() + PACKET;
            self.packets.extend([0x47, 0x1f, 0xff, 0x10]);
            self.packets.resize(end, 0);
        }
        Ok(self.take_messages())
    }

    /// Duration of the pictures, and bytes of all units, that wait for another stream.
    pub fn held(&self) -> (u64, u64) {
        let pictures = &self.streams[0].waiting;
        let span = pictures.front().zip(pictures.back());
        (
            span.map_or(0, |(first, last)| last.dts.saturating_sub(first.dts)),
            self.held_bytes,
        )
    }

    /// Whether more than the next unit of any stream waits. Without new units, nothing of it can
    /// be sent any more.
    pub fn is_backed_up(&self) -> bool {
        self.streams.iter().any(|s| s.waiting.len() > 1)
    }

    /// Writes the unit that is decoded first; the picture, and then the lower track, on a tie.
    fn write_next(&mut self) -> Result<()> {
        let next = (0..self.streams.len())
            .filter_map(|index| Some((self.streams[index].waiting.front()?.dts, index)))
            .min();
        let Some((_, index)) = next else {
            return Ok(());
        };
        let Some(unit) = self.streams[index].waiting.pop_front() else {
            return Ok(());
        };
        let bytes = unit.buffer.map_readable().context("read a coded unit")?;
        self.held_bytes -= bytes.len() as u64;
        if bytes.is_empty() {
            return Ok(());
        }
        let (pts, dts) = (ticks(unit.pts) + EPOCH, ticks(unit.dts) + EPOCH);
        let adts = unit.adts.as_ref().map_or(&[][..], |header| header);
        let head = pes_header(self.streams[index].id, pts, dts, adts, bytes.len());
        let mut payload = Payload {
            head: &head,
            body: &bytes,
        };
        self.packets.reserve((payload.len() / PAYLOAD + 5) * PACKET);
        let mut is_start = true;
        while payload.len() > 0 {
            let mut pcr = None;
            if index == 0 {
                let clock = dts - PCR_LEAD;
                self.write_due_tables(clock);
                if self.pcr_due.is_none_or(|due| clock > due) {
                    self.pcr_due = Some(clock + PCR_INTERVAL);
                    pcr = Some(clock);
                }
            }
            let stream = &mut self.streams[index];
            let adaptation = Adaptation {
                is_random_access: is_start && unit.is_random_access,
                pcr,
            };
            write_packet(
                &mut self.packets,
                stream.pid,
                &mut stream.counter,
                is_start,
                adaptation,
                &mut payload,
            );
            is_start = false;
        }
        // Sound can leave before the first picture, and its message needs a time too.
        if index == 0 || self.at_ns.is_none() {
            self.at_ns = Some(unit.dts);
        }
        Ok(())
    }

    fn write_due_tables(&mut self, clock: u64) {
        for table in &mut self.tables {
            if table.due.is_some_and(|due| clock <= due) {
                continue;
            }
            table.due = Some(table.due.unwrap_or(clock) + TABLE_INTERVAL);
            write_section(
                &mut self.packets,
                table.pid,
                &mut table.counter,
                &table.section,
            );
        }
    }

    fn take_messages(&mut self) -> Option<gst::Buffer> {
        let whole = self.packets.len() / MESSAGE * MESSAGE;
        if whole == 0 {
            return None;
        }
        let rest = self.packets[whole..].to_vec();
        let mut messages = std::mem::replace(&mut self.packets, rest);
        messages.truncate(whole);
        let mut buffer = gst::Buffer::from_mut_slice(messages);
        if let Some(buffer) = buffer.get_mut() {
            let at = self.at_ns.map(gst::ClockTime::from_nseconds);
            buffer.set_pts(at);
            buffer.set_dts(at);
        }
        Some(buffer)
    }
}

impl Stream {
    /// The ADTS header of an AAC frame of this many bytes.
    fn frame_header(&mut self, caps: &gst::Caps, bytes: usize) -> Result<[u8; 7]> {
        let is_known = |(known, _): &(gst::Caps, _)| known == caps;
        if !self.format.as_ref().is_some_and(is_known) {
            self.format = Some((caps.clone(), adts_template(caps)?));
        }
        let mut header = self.format.as_ref().context("sound format")?.1;
        let size = bytes + header.len();
        if size > 0x1fff {
            bail!("AAC frame of {bytes} bytes");
        }
        header[3] |= (size >> 11) as u8;
        header[4] = (size >> 3) as u8;
        header[5] |= (size << 5) as u8;
        Ok(header)
    }
}

/// An ADTS header without the size, from the decoder settings in the caps.
fn adts_template(caps: &gst::Caps) -> Result<[u8; 7]> {
    let settings = caps
        .structure(0)
        .and_then(|s| s.get::<gst::Buffer>("codec_data").ok())
        .context("AAC without codec_data")?;
    let settings = settings.map_readable().context("read codec_data")?;
    let &[first, second, ..] = settings.as_slice() else {
        bail!("AAC codec_data of {} bytes", settings.len());
    };
    let object_type = first >> 3;
    if !(1..=4).contains(&object_type) {
        bail!("AAC object type {object_type} has no ADTS form");
    }
    let rate = (first & 7) << 1 | second >> 7;
    let channels = second >> 3 & 0xf;
    // MPEG-4, no checksum, and a buffer fullness of 0x7ff: variable rate.
    Ok([
        0xff,
        0xf1,
        (object_type - 1) << 6 | rate << 2 | channels >> 2,
        (channels & 3) << 6,
        0,
        0x1f,
        0xfc,
    ])
}

fn ticks(ns: u64) -> u64 {
    (u128::from(ns) * 9 / 100_000) as u64
}

/// The start of a PES packet, up to and with the header of the frame.
fn pes_header(id: u8, pts: u64, dts: u64, adts: &[u8], body: usize) -> Vec<u8> {
    let has_dts = pts != dts;
    let times = if has_dts { 10 } else { 5 };
    let length = 3 + times + adts.len() + body;
    // Zero means open-ended, which only pictures may be.
    let length = u16::try_from(length).unwrap_or(0).to_be_bytes();
    let mut head = Vec::with_capacity(32);
    head.extend([0, 0, 1, id, length[0], length[1], 0x81]);
    head.extend([if has_dts { 0xc0 } else { 0x80 }, times as u8]);
    let mut put = |mark: u8, time: u64| {
        let high = (time >> 14) as u16 | 1;
        let low = (time << 1) as u16 | 1;
        head.push(mark << 4 | (time >> 29) as u8 & 0x0e | 1);
        head.extend(high.to_be_bytes());
        head.extend(low.to_be_bytes());
    };
    if has_dts {
        put(3, pts);
        put(1, dts);
    } else {
        put(2, pts);
    }
    head.extend(adts);
    head
}

struct Payload<'a> {
    head: &'a [u8],
    body: &'a [u8],
}

impl Payload<'_> {
    fn len(&self) -> usize {
        self.head.len() + self.body.len()
    }

    fn move_to(&mut self, out: &mut Vec<u8>, bytes: usize) {
        let (head, rest) = self.head.split_at(bytes.min(self.head.len()));
        out.extend_from_slice(head);
        self.head = rest;
        let (body, rest) = self.body.split_at(bytes - head.len());
        out.extend_from_slice(body);
        self.body = rest;
    }
}

#[derive(Default)]
struct Adaptation {
    is_random_access: bool,
    /// In 90 kHz ticks.
    pcr: Option<u64>,
}

fn write_packet(
    out: &mut Vec<u8>,
    pid: u16,
    counter: &mut u8,
    is_start: bool,
    adaptation: Adaptation,
    payload: &mut Payload,
) {
    *counter = (*counter + 1) & 0xf;
    let fields = if adaptation.pcr.is_some() {
        8
    } else if adaptation.is_random_access {
        2
    } else {
        0
    };
    // A short payload is pushed to the end of the packet by a longer adaptation field. The field
    // has two bytes at least, so a byte of payload may have to go into a packet of its own.
    let missing = PAYLOAD.saturating_sub(payload.len());
    let adaptation_bytes = match fields.max(missing) {
        1 => 2,
        bytes => bytes,
    };
    let start = if is_start { 0x40 } else { 0 };
    let control = if adaptation_bytes > 0 { 0x30 } else { 0x10 };
    out.extend([
        0x47,
        start | (pid >> 8) as u8,
        pid as u8,
        control | *counter,
    ]);
    if adaptation_bytes > 0 {
        let end = out.len() + adaptation_bytes;
        let random_access = u8::from(adaptation.is_random_access) << 6;
        let has_pcr = u8::from(adaptation.pcr.is_some()) << 4;
        out.extend([adaptation_bytes as u8 - 1, random_access | has_pcr]);
        if let Some(pcr) = adaptation.pcr {
            out.extend(((pcr >> 1) as u32).to_be_bytes());
            out.extend([(pcr << 7) as u8 | 0x7e, 0]);
        }
        out.resize(end, 0xff);
    }
    payload.move_to(out, PAYLOAD - adaptation_bytes);
}

fn write_section(out: &mut Vec<u8>, pid: u16, counter: &mut u8, section: &[u8]) {
    let mut payload = Payload {
        // The section starts right after this pointer.
        head: &[0],
        body: section,
    };
    let mut is_start = true;
    while payload.len() > 0 {
        let none = Adaptation::default();
        write_packet(out, pid, counter, is_start, none, &mut payload);
        is_start = false;
    }
}

/// Program 1, described on [`PMT_PID`].
fn pat() -> Vec<u8> {
    let pid = PMT_PID.to_be_bytes();
    section(0x00, &[0, 1, 0xe0 | pid[0], pid[1]])
}

fn pmt(codec: VideoCodec, audio_tracks: usize) -> Result<Vec<u8>> {
    let (kind, descriptors): (u8, &[u8]) = match codec {
        VideoCodec::H264 => (0x1b, b"\x05\x08HDMV\xff\x1b\x44\x3f"),
        VideoCodec::H265 => (0x24, b""),
        VideoCodec::Av1 => bail!("AV1 has no place in a transport stream"),
    };
    let mut body = vec![0xe0 | (VIDEO_PID >> 8) as u8, VIDEO_PID as u8, 0xf0, 0];
    let mut describe = |kind: u8, pid: u16, descriptors: &[u8]| {
        let pid = pid.to_be_bytes();
        body.extend([kind, 0xe0 | pid[0], pid[1], 0xf0, descriptors.len() as u8]);
        body.extend(descriptors);
    };
    describe(kind, VIDEO_PID, descriptors);
    for track in 1..=audio_tracks {
        describe(0x0f, VIDEO_PID + track as u16, &[]);
    }
    // Header, body and checksum have to fit one section.
    if body.len() > 1_024 - 12 {
        bail!("{audio_tracks} audio tracks do not fit the map of a transport stream");
    }
    Ok(section(0x02, &body))
}

/// Version 0 of a table in one section, for stream or program 1.
fn section(table: u8, body: &[u8]) -> Vec<u8> {
    let length = (5 + body.len() + 4) as u16 | 0xb000;
    let mut section = vec![table];
    section.extend(length.to_be_bytes());
    section.extend([0, 1, 0xc1, 0, 0]);
    section.extend(body);
    section.extend(crc32(&section).to_be_bytes());
    section
}

/// The checksum of MPEG-2 sections.
fn crc32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte) << 24, |crc, _| {
            crc << 1 ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 }
        })
    })
}

#[cfg(test)]
mod tests;
