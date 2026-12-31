//! Read Program Specific Information (PSI) tables before the demuxer. The program association table (PAT)
//! locates a program map (PMT), which lists the packet identifiers (PIDs) of its streams.
//!
//! Tracks are ranked over the *declared* audio PIDs (PMT), not over pads that
//! happened to appear: a silent or missing PID must never shift the others and
//! put the wrong language on air.

const PACKET_LEN: usize = 188;
const SYNC_BYTE: u8 = 0x47;
const PAT_PID: u16 = 0;
const PAT_TABLE_ID: u8 = 0x00;
const PMT_TABLE_ID: u8 = 0x02;
const MAX_SECTION_LEN: usize = 1024;
const CRC_LEN: usize = 4;
/// Stream types: 0x03 MPEG-1 audio, 0x04 MPEG-2 audio, 0x0F ADTS AAC, 0x11 LATM AAC,
/// 0x81 AC-3, 0x87 E-AC-3.
const AUDIO_STREAM_TYPES: [u8; 6] = [0x03, 0x04, 0x0F, 0x11, 0x81, 0x87];

/// DVB (Digital Video Broadcasting) sends these as private data and names the codec in a descriptor.
const PRIVATE_STREAM_TYPE: u8 = 0x06;
const REGISTRATION_TAG: u8 = 0x05;
/// MPEG-TS registration descriptors (BSSD identifies SMPTE 302M PCM audio).
const REGISTERED_AUDIO: [&[u8]; 7] = [
    b"AC-3", b"EAC3", b"AC-4", b"Opus", b"BSSD", b"DTS1", b"DTS2",
];
/// DVB descriptors: AC-3, E-AC-3, DTS, AAC.
const AUDIO_DESCRIPTOR_TAGS: [u8; 4] = [0x6A, 0x7A, 0x7B, 0x7C];

/// CRC-32/MPEG-2; zero over a whole section means it is intact.
fn crc32_mpeg(data: &[u8]) -> u32 {
    data.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ (u32::from(byte) << 24), |c, _| {
            if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            }
        })
    })
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// A sender may announce the next table before it applies.
fn is_current(section: &[u8]) -> bool {
    section[5] & 1 != 0
}

/// Reassembles one PSI section spread over several TS packets.
#[derive(Default)]
struct SectionAssembler {
    buffer: Vec<u8>,
    collecting: bool,
}

impl SectionAssembler {
    /// The packet that starts a section may first carry the end of the one before, so up to two
    /// sections end in it.
    fn push(&mut self, payload: &[u8], starts_section: bool) -> [Option<Vec<u8>>; 2] {
        if !starts_section {
            return [self.append(payload), None];
        }
        // `pointer` gives the byte offset before the new section starts (`tail` finishes the previous section).
        let parts = payload
            .split_first()
            .and_then(|(pointer, rest)| rest.split_at_checked(usize::from(*pointer)));
        let Some((tail, body)) = parts else {
            self.collecting = false;
            return [None, None];
        };
        let finished = self.append(tail);
        self.buffer.clear();
        self.collecting = true;
        [finished, self.append(body)]
    }

    fn append(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        if !self.collecting {
            return None;
        }
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() < 3 {
            return None;
        }
        let total = 3 + usize::from(be16(&self.buffer, 1) & 0x0FFF);
        if total > MAX_SECTION_LEN {
            self.collecting = false;
            return None;
        }
        if self.buffer.len() < total {
            return None;
        }
        self.collecting = false;
        let section = self.buffer[..total].to_vec();
        (total >= 8 + CRC_LEN && crc32_mpeg(&section) == 0).then_some(section)
    }
}

/// Program 0 is the Network Information Table (NIT), not a PMT.
fn first_pmt_pid(pat: &[u8]) -> Option<u16> {
    pat[8..pat.len() - CRC_LEN]
        .as_chunks::<4>()
        .0
        .iter()
        .find(|entry| be16(*entry, 0) != 0)
        .map(|entry| be16(entry, 2) & 0x1FFF)
}

/// A track that cannot be decoded still takes its number: skipping it would put the next language
/// in its place.
fn names_audio(mut descriptors: &[u8]) -> bool {
    while let [tag, length, rest @ ..] = descriptors {
        let Some((body, next)) = rest.split_at_checked(usize::from(*length)) else {
            return false;
        };
        let is_registered =
            *tag == REGISTRATION_TAG && REGISTERED_AUDIO.iter().any(|id| body.starts_with(id));
        if is_registered || AUDIO_DESCRIPTOR_TAGS.contains(tag) {
            return true;
        }
        descriptors = next;
    }
    false
}

fn audio_pids(pmt: &[u8]) -> Option<Vec<u16>> {
    let end = pmt.len() - CRC_LEN;
    if end < 12 {
        return None;
    }
    let mut at = 12 + usize::from(be16(pmt, 10) & 0x0FFF);
    let mut pids = Vec::new();
    while at + 5 <= end {
        let next = at + 5 + usize::from(be16(pmt, at + 3) & 0x0FFF);
        let is_private_audio = pmt[at] == PRIVATE_STREAM_TYPE
            && pmt[at + 5..end]
                .get(..next - at - 5)
                .is_some_and(names_audio);
        if is_private_audio || AUDIO_STREAM_TYPES.contains(&pmt[at]) {
            pids.push(be16(pmt, at + 1) & 0x1FFF);
        }
        at = next;
    }
    pids.sort_unstable();
    pids.dedup();
    Some(pids)
}

/// Program clock reference in 27 MHz ticks (33-bit 90 kHz base and 9-bit extension in `0..=299`),
/// if the packet carries a valid one.
fn clock_reference(packet: &[u8]) -> Option<u64> {
    // 0x20: adaptation field present; packet[4]: adaptation length; 0x10: PCR flag.
    let has_adaptation = packet[3] & 0x20 != 0;
    let has_reference = has_adaptation && packet[4] >= 7 && packet[5] & 0x10 != 0;
    let extension = has_reference.then(|| u64::from(be16(packet, 10) & 0x01FF))?;
    (extension < 300).then(|| {
        let base = (u64::from(u32::from_be_bytes([
            packet[6], packet[7], packet[8], packet[9],
        ])) << 1)
            | u64::from(packet[10] >> 7);
        base * 300 + extension
    })
}

/// What one push found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Latest declared audio PIDs, ascending. None means keep the previous list.
    pub audio_pids: Option<Vec<u16>>,
    /// Sender clock samples in 27 MHz ticks since the last discontinuity in this batch.
    pub references: Vec<u64>,
    /// The clock stream signalled a break. Reset timing before using these samples.
    pub discontinuity: bool,
}

/// Streaming reader for the first program in the PAT: feed raw TS bytes, get the audio PID list whenever a PMT completes.
#[derive(Default)]
pub struct ProgramMapReader {
    pending: Vec<u8>,
    pat: SectionAssembler,
    pmt: SectionAssembler,
    pmt_pid: Option<u16>,
    clock_pid: Option<u16>,
}

impl ProgramMapReader {
    /// Consume a chunk on the source streaming thread. Keep partial packets and
    /// table sections for the next call, even if this call yields no updates.
    pub fn push(&mut self, bytes: &[u8]) -> Found {
        self.pending.extend_from_slice(bytes);
        let mut found = Found::default();
        let mut at = 0;
        while at + PACKET_LEN <= self.pending.len() {
            if self.pending[at] != SYNC_BYTE {
                at += 1;
                continue;
            }
            let packet: Vec<u8> = self.pending[at..at + PACKET_LEN].to_vec();
            // 0x80: Transport Error Indicator (TEI); the packet is damaged, so even its PID is untrusted.
            if packet[1] & 0x80 != 0 {
                at += PACKET_LEN;
                continue;
            }
            if self.clock_pid == Some(be16(&packet, 1) & 0x1FFF) {
                if packet[3] & 0x20 != 0 && packet[4] > 0 && packet[5] & 0x80 != 0 {
                    found.discontinuity = true;
                    found.references.clear();
                }
                found.references.extend(clock_reference(&packet));
            }
            found.audio_pids = self.read_packet(&packet).or(found.audio_pids);
            at += PACKET_LEN;
        }
        self.pending.drain(..at);
        found
    }

    fn read_packet(&mut self, packet: &[u8]) -> Option<Vec<u16>> {
        let pid = be16(packet, 1) & 0x1FFF;
        if pid != PAT_PID && Some(pid) != self.pmt_pid {
            return None;
        }
        // 0x40: Payload Unit Start Indicator (PUSI).
        let starts_section = packet[1] & 0x40 != 0;
        // Adaptation-field control bits: 01 = payload only, 11 = adaptation field then payload.
        let payload = match (packet[3] >> 4) & 0b11 {
            0b01 => &packet[4..],
            0b11 => packet.get(5 + usize::from(packet[4])..)?,
            _ => return None,
        };
        if pid == PAT_PID {
            let sections = self.pat.push(payload, starts_section);
            for section in sections.iter().flatten() {
                if section[0] == PAT_TABLE_ID && is_current(section) {
                    self.pmt_pid = first_pmt_pid(section).or(self.pmt_pid);
                }
            }
            return None;
        }
        let sections = self.pmt.push(payload, starts_section);
        let is_map = |s: &&Vec<u8>| s[0] == PMT_TABLE_ID && is_current(s);
        let latest = sections.iter().flatten().rfind(is_map)?;
        self.clock_pid = Some(be16(latest, 8) & 0x1FFF);
        audio_pids(latest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PMT_PID: u16 = 0x20;

    fn section(table_id: u8, body: &[u8]) -> Vec<u8> {
        versioned_section(table_id, 0xC1, body)
    }

    fn versioned_section(table_id: u8, version: u8, body: &[u8]) -> Vec<u8> {
        let length = (5 + body.len() + CRC_LEN) as u16;
        let mut out = vec![table_id];
        out.extend((0xB000 | length).to_be_bytes());
        out.extend([0, 1, version, 0, 0]);
        out.extend(body);
        let crc = crc32_mpeg(&out);
        out.extend(crc.to_be_bytes());
        out
    }

    fn packets(pid: u16, section: &[u8]) -> Vec<u8> {
        let mut payload = vec![0u8];
        payload.extend(section);
        let mut out = Vec::new();
        for (index, chunk) in payload.chunks(184).enumerate() {
            let start = if index == 0 { 0x4000 } else { 0 };
            out.push(SYNC_BYTE);
            out.extend((start | pid).to_be_bytes());
            out.push(0x10 | index as u8);
            out.extend(chunk);
            out.resize(out.len() + 184 - chunk.len(), 0xFF);
        }
        out
    }

    fn pat() -> Vec<u8> {
        packets(
            PAT_PID,
            &section(PAT_TABLE_ID, &[0, 1, 0xE0, PMT_PID as u8]),
        )
    }

    fn pmt(streams: &[(u8, u16)], descriptor_len: usize) -> Vec<u8> {
        let mut body = vec![0xE1, 0x00, 0xF0, 0x00];
        for &(stream_type, pid) in streams {
            body.push(stream_type);
            body.extend((0xE000 | pid).to_be_bytes());
            body.extend((0xF000 | descriptor_len as u16).to_be_bytes());
            body.extend(vec![0xAA; descriptor_len]);
        }
        packets(PMT_PID, &section(PMT_TABLE_ID, &body))
    }

    #[test]
    fn ranks_declared_audio_pids_regardless_of_pmt_order() {
        let mut reader = ProgramMapReader::default();
        assert_eq!(reader.push(&pat()), Found::default());
        let map = pmt(
            &[(0x1B, 0x100), (0x0F, 0x106), (0x0F, 0x105), (0x04, 0x101)],
            0,
        );
        assert_eq!(
            reader.push(&map).audio_pids,
            Some(vec![0x101, 0x105, 0x106])
        );
    }

    #[test]
    fn counts_audio_that_only_a_descriptor_names() {
        let ac3: &[u8] = &[0x05, 4, b'A', b'C', b'-', b'3', 0x6A, 3, 0xC0, 0x42, 0x08];
        let cases: [(&[u8], bool); 7] = [
            (ac3, true),
            (&[0x0A, 4, b'p', b'o', b'r', 0, 0x7A, 1, 0], true),
            (&[0x05, 4, b'B', b'S', b'S', b'D'], true),
            (&[0x59, 8, b'p', b'o', b'r', 0x10, 0, 1, 0, 1], false),
            (&[0x05, 4, b'K', b'L', b'V', b'A'], false),
            (&[0x0A, 9, 0x6A], false),
            (&[], false),
        ];
        for (descriptors, is_audio) in cases {
            let mut body = vec![0xE1, 0x00, 0xF0, 0x00];
            let streams: [(u8, u16, &[u8]); 3] = [
                (0x0F, 0x101, &[]),
                (0x06, 0x102, descriptors),
                (0x0F, 0x103, &[]),
            ];
            for (stream_type, pid, info) in streams {
                body.push(stream_type);
                body.extend((0xE000 | pid).to_be_bytes());
                body.extend((0xF000 | info.len() as u16).to_be_bytes());
                body.extend(info);
            }
            let mut reader = ProgramMapReader::default();
            reader.push(&pat());
            let map = packets(PMT_PID, &section(PMT_TABLE_ID, &body));
            let expected = if is_audio {
                vec![0x101, 0x102, 0x103]
            } else {
                vec![0x101, 0x103]
            };
            let found = reader.push(&map).audio_pids;
            assert_eq!(found, Some(expected), "{descriptors:02x?}");
        }
    }

    #[test]
    fn reassembles_multi_packet_pmt_from_misaligned_chunks() {
        let streams: Vec<(u8, u16)> = (0..16).map(|n| (0x0F, 0x200 + n)).collect();
        let map = pmt(&streams, 20);
        assert!(map.len() > PACKET_LEN);
        let mut stream = vec![0x00, 0x12];
        stream.extend(pat());
        stream.extend(map);
        let mut reader = ProgramMapReader::default();
        let found = stream
            .chunks(77)
            .filter_map(|c| reader.push(c).audio_pids)
            .last();
        assert_eq!(found.map(|pids| pids.len()), Some(16));
    }

    #[test]
    fn waits_until_an_announced_map_applies() {
        let mut reader = ProgramMapReader::default();
        reader.push(&pat());
        let body = [0xE1, 0, 0xF0, 0, 0x0F, 0xE1, 1, 0xF0, 0];
        let next = versioned_section(PMT_TABLE_ID, 0xC0, &body);
        assert_eq!(reader.push(&packets(PMT_PID, &next)), Found::default());
        let twice = pmt(&[(0x0F, 0x101), (0x0F, 0x101), (0x0F, 0x102)], 0);
        assert_eq!(reader.push(&twice).audio_pids, Some(vec![0x101, 0x102]));
    }

    #[test]
    fn reads_both_sections_of_a_shared_packet() {
        let mut reader = ProgramMapReader::default();
        reader.push(&pat());
        let map = pmt(&[(0x0F, 0x101)], 180);
        let (first, second) = map.split_at(PACKET_LEN);
        // Header, body, and CRC, less what fits after the pointer of the first packet.
        let tail_len = 8 + 4 + 5 + 180 + CRC_LEN - 183;
        let mut shared = second[..4].to_vec();
        shared[1] |= 0x40;
        shared.push(tail_len as u8);
        shared.extend(&second[4..4 + tail_len]);
        let body = [0xE1, 0, 0xF0, 0, 0x0F, 0xE1, 2, 0xF0, 0];
        shared.extend(section(PMT_TABLE_ID, &body));
        shared.resize(PACKET_LEN, 0xFF);
        assert_eq!(reader.push(first), Found::default());
        assert_eq!(reader.push(&shared).audio_pids, Some(vec![0x102]));
        let last = reader.push(&pmt(&[(0x0F, 0x103)], 0));
        assert_eq!(last.audio_pids, Some(vec![0x103]));
    }

    #[test]
    fn reads_the_clock_reference_of_the_program_only() {
        let mut reader = ProgramMapReader::default();
        reader.push(&pat());
        reader.push(&pmt(&[(0x0F, 0x101)], 0));
        // Base 2^33 - 1 and extension 299: the last value before the wrap.
        let reference = |pid: u16| {
            let mut packet = vec![SYNC_BYTE, (pid >> 8) as u8, pid as u8, 0x20, 183, 0x10];
            packet.extend([0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x2B]);
            packet.resize(PACKET_LEN, 0xFF);
            packet
        };
        assert!(reader.push(&reference(0x101)).references.is_empty());
        let last = (1u64 << 33) * 300 - 1;
        let p = reference(0x100);
        assert_eq!(
            reader.push(&[p.clone(), p].concat()).references,
            vec![last, last]
        );
        let mut damaged = reference(0x100);
        damaged[1] |= 0x80;
        let mut impossible = reference(0x100);
        impossible[11] = 0xFF;
        let refused = reader.push(&[damaged, impossible].concat());
        assert_eq!(refused, Found::default());
        let mut restart = reference(0x100);
        restart[5] |= 0x80;
        let found = reader.push(&[reference(0x100), restart].concat());
        assert!(found.discontinuity);
        assert_eq!(found.references, vec![last]);
    }

    #[test]
    fn ignores_corrupted_sections_and_survives_garbage() {
        let mut reader = ProgramMapReader::default();
        reader.push(&pat());
        let mut map = pmt(&[(0x0F, 0x101)], 0);
        map[25] ^= 0xFF;
        assert_eq!(reader.push(&map), Found::default());
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..200_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if seed.is_multiple_of(9) {
                    SYNC_BYTE
                } else {
                    (seed >> 24) as u8
                }
            })
            .collect();
        for chunk in noise.chunks(1316) {
            reader.push(chunk);
        }
    }
}
