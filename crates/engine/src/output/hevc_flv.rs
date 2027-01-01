//! Prepare H.265 pictures for the Enhanced RTMP muxer. A network abstraction
//! layer (NAL) unit carries coded picture data or decoder instructions; Annex B
//! separates NAL units with start codes (`00 00 01` or `00 00 00 01`).
//! FLV uses 4-byte lengths in place of start codes and sends decoder settings separately.

// Video, Sequence, and Picture Parameter Set NAL unit types.
const NAL_VPS: u8 = 32;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;
const NAL_DELIMITER: u8 = 35;
const NAL_HEADER_LEN: usize = 2;
const START_CODE: [u8; 3] = [0, 0, 1];

fn kind(nal: &[u8]) -> Option<u8> {
    nal.first().map(|byte| (byte >> 1) & 0b11_1111)
}

/// The NAL units of an Annex B access unit, without start codes.
fn nals(unit: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = memchr::memmem::find_iter(unit, &START_CODE)
        .map(|at| at + START_CODE.len())
        .collect();
    let ends = starts
        .iter()
        .skip(1)
        .map(|start| start - START_CODE.len())
        .chain([unit.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let nal = &unit[start..end];
            // The zeros of a longer start code, or of padding: a NAL unit never ends in one.
            let len = nal
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |at| at + 1);
            &nal[..len]
        })
        .filter(|nal| nal.len() > NAL_HEADER_LEN)
        .collect()
}

/// Strips H.265 emulation-prevention bytes (`0x03` inserted after two `0x00` bytes
/// so payloads never mimic Annex B start codes) for the first `len` bytes.
fn unescaped(payload: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(len);
    let mut zeros = 0;
    for &byte in payload {
        if plain.len() == len {
            break;
        }
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        plain.push(byte);
    }
    (plain.len() == len).then_some(plain)
}

/// Build the decoder record for 8-bit 4:2:0 video. Return None for missing parameter
/// sets, an incomplete profile header or a set too long for its 16-bit length.
pub fn configuration_record(keyframe: &[u8]) -> Option<Vec<u8>> {
    const VERSION_1: u8 = 1;
    // ISO/IEC 14496-15 HEVCDecoderConfigurationRecord fields:
    // profile/tier/level block (12 bytes), then 8 fixed bytes (unknown segmentation/parallelism, 4:2:0, 8-bit, unknown rate).
    const PROFILE_TIER_LEVEL_LEN: usize = 12;
    const FIXED_FIELDS: [u8; 8] = [0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0];
    const LENGTHS_OF_4_BYTES: u8 = 3;
    const IS_COMPLETE: u8 = 0x80;

    let nals = nals(keyframe);
    let find = |wanted| nals.iter().find(|nal| kind(nal) == Some(wanted)).copied();
    let sps = find(NAL_SPS)?;
    let start = unescaped(&sps[NAL_HEADER_LEN..], 1 + PROFILE_TIER_LEVEL_LEN)?;
    let temporal_layers = ((start[0] >> 1) & 0b111) + 1;
    let is_nested = start[0] & 1;

    let mut record = vec![VERSION_1];
    record.extend_from_slice(&start[1..]);
    record.extend_from_slice(&FIXED_FIELDS);
    record.push(temporal_layers << 3 | is_nested << 2 | LENGTHS_OF_4_BYTES);
    let sets = [
        (NAL_VPS, find(NAL_VPS)?),
        (NAL_SPS, sps),
        (NAL_PPS, find(NAL_PPS)?),
    ];
    record.push(sets.len() as u8);
    for (kind, set) in sets {
        record.extend_from_slice(&[IS_COMPLETE | kind, 0, 1]);
        record.extend_from_slice(&u16::try_from(set.len()).ok()?.to_be_bytes());
        record.extend_from_slice(set);
    }
    Some(record)
}

/// Prefix each retained NAL unit with a four-byte big-endian length. Omit
/// delimiters and parameter sets carried by the decoder record.
pub fn with_lengths(unit: &[u8]) -> Vec<u8> {
    let mut sample = Vec::with_capacity(unit.len() + 16);
    for nal in nals(unit) {
        if matches!(kind(nal), Some(NAL_VPS | NAL_SPS | NAL_PPS | NAL_DELIMITER)) {
            continue;
        }
        sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        sample.extend_from_slice(nal);
    }
    sample
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const VPS: [u8; 6] = [0x40, 0x01, 0x0c, 0x01, 0xff, 0xff];
    /// Main profile, level 4.1, with the escapes that real streams have.
    const SPS: [u8; 19] = [
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x7b, 0xa0,
    ];
    const PPS: [u8; 4] = [0x44, 0x01, 0xc0, 0xf1];
    const IDR: [u8; 5] = [0x26, 0x01, 0xaf, 0x00, 0x80];

    pub fn keyframe() -> Vec<u8> {
        let delimiter = [0x46, 0x01, 0x10];
        let mut unit = vec![0];
        for nal in [&delimiter[..], &VPS, &SPS, &PPS, &IDR] {
            unit.extend_from_slice(&START_CODE);
            unit.extend_from_slice(nal);
            unit.push(0);
        }
        unit
    }

    #[test]
    fn describes_the_stream_from_its_parameter_sets() {
        let record = configuration_record(&keyframe()).unwrap();
        let profile_tier_level = [0x01, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 0x7b];
        assert_eq!(record[1..13], profile_tier_level);
        assert_eq!(
            record[13..23],
            [0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0x0f, 3]
        );
        let sets = [
            &[0xa0, 0, 1, 0, 6][..],
            &VPS,
            &[0xa1, 0, 1, 0, 19],
            &SPS,
            &[0xa2, 0, 1, 0, 4],
            &PPS,
        ];
        assert_eq!(record[23..], sets.concat());
    }

    #[test]
    fn refuses_a_keyframe_without_parameter_sets() {
        let picture = [&START_CODE[..], &IDR].concat();
        let short_sps = [
            &START_CODE[..],
            &VPS,
            &START_CODE,
            &SPS[..8],
            &START_CODE,
            &PPS,
        ]
        .concat();
        for broken in [&picture[..], &short_sps, &[], &[0, 0, 1]] {
            assert!(configuration_record(broken).is_none(), "{broken:02x?}");
        }
    }

    /// The plain search that the fast one replaced.
    fn starts_one_by_one(unit: &[u8]) -> Vec<usize> {
        let windows = unit.windows(START_CODE.len()).enumerate();
        windows
            .filter(|(_, window)| *window == START_CODE)
            .map(|(at, _)| at + START_CODE.len())
            .collect()
    }

    #[test]
    fn finds_every_start_code_at_any_distance() {
        let mut noise = crate::stopwatch::noise(3);
        for len in 0..600 {
            // Only zeros, ones and twos: start codes, near misses and runs of zeros everywhere.
            let unit: Vec<u8> = (0..len).map(|_| (noise() >> 8) as u8 % 3).collect();
            let found = memchr::memmem::find_iter(&unit, &START_CODE);
            let found: Vec<usize> = found.map(|at| at + START_CODE.len()).collect();
            assert_eq!(found, starts_one_by_one(&unit));
        }
    }

    #[test]
    fn keeps_only_the_picture_with_its_length() {
        assert_eq!(
            with_lengths(&keyframe()),
            [&[0, 0, 0, 5][..], &IDR].concat()
        );
    }
}
