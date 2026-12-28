//! Blackmagic DeckLink SDI cards: connectors, picture limits, and the mode each one needs.
//!
//! Sources: DeckLink SDK manual (March 2026), section 2.4.11, and the technical specifications.

use serde::{Deserialize, Serialize};

use crate::media::VideoFormat;

const FIRST_INPUT_ONLY: &[u8] = &[1];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecklinkCard {
    #[serde(rename = "duo_2")]
    Duo2,
    #[serde(rename = "duo_2_mini")]
    Duo2Mini,
    #[serde(rename = "quad_2")]
    Quad2,
    #[serde(rename = "8k_pro")]
    EightKPro,
    #[serde(rename = "8k_pro_g2")]
    EightKProG2,
    #[serde(rename = "8k_pro_mini")]
    EightKProMini,
    #[serde(rename = "4k_extreme_12g")]
    FourKExtreme12G,
    #[serde(rename = "studio_4k")]
    Studio4K,
    #[serde(rename = "sdi_4k")]
    Sdi4K,
    #[serde(rename = "mini_recorder_4k")]
    MiniRecorder4K,
    #[serde(rename = "mini_recorder_hd")]
    MiniRecorderHd,
    #[serde(rename = "sdi_micro")]
    SdiMicro,
}

/// Card mode in which every SDI connector is an input of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndependentInputs {
    /// Set per pair of connectors.
    TwoSubDevicesHalf,
    /// Set for the whole card.
    FourSubDevicesHalf,
}

struct CardSpec {
    /// SDI connector of each sub-device, in SDK order, with independent inputs.
    connectors: &'static [u8],
    /// `None` when the card stops at 1080p60.
    uhd_max_fps: Option<u32>,
    mode: Option<IndependentInputs>,
}

impl DecklinkCard {
    const fn spec(self) -> CardSpec {
        match self {
            Self::Duo2 | Self::Duo2Mini => CardSpec {
                connectors: &[1, 3, 2, 4],
                uhd_max_fps: None,
                mode: Some(IndependentInputs::TwoSubDevicesHalf),
            },
            Self::Quad2 => CardSpec {
                connectors: &[1, 3, 5, 7, 2, 4, 6, 8],
                uhd_max_fps: None,
                mode: Some(IndependentInputs::TwoSubDevicesHalf),
            },
            Self::EightKPro | Self::EightKProG2 | Self::EightKProMini => CardSpec {
                connectors: &[1, 3, 2, 4],
                uhd_max_fps: Some(60),
                mode: Some(IndependentInputs::FourSubDevicesHalf),
            },
            Self::FourKExtreme12G => CardSpec {
                connectors: FIRST_INPUT_ONLY,
                uhd_max_fps: Some(60),
                mode: None,
            },
            Self::Studio4K | Self::Sdi4K | Self::MiniRecorder4K => CardSpec {
                connectors: FIRST_INPUT_ONLY,
                uhd_max_fps: Some(30),
                mode: None,
            },
            Self::MiniRecorderHd | Self::SdiMicro => CardSpec {
                connectors: FIRST_INPUT_ONLY,
                uhd_max_fps: None,
                mode: None,
            },
        }
    }

    pub const fn input_count(self) -> usize {
        self.spec().connectors.len()
    }

    /// How the driver's name for the model starts, whatever the variant.
    pub const fn model_family(self) -> &'static str {
        match self {
            Self::Duo2 | Self::Duo2Mini => "DeckLink Duo 2",
            Self::Quad2 => "DeckLink Quad 2",
            Self::EightKPro | Self::EightKProG2 | Self::EightKProMini => "DeckLink 8K Pro",
            Self::FourKExtreme12G => "DeckLink 4K Extreme 12G",
            Self::Studio4K => "DeckLink Studio 4K",
            Self::Sdi4K => "DeckLink SDI 4K",
            Self::MiniRecorder4K => "DeckLink Mini Recorder 4K",
            Self::MiniRecorderHd => "DeckLink Mini Recorder HD",
            Self::SdiMicro => "DeckLink SDI Micro",
        }
    }

    pub const fn independent_inputs(self) -> Option<IndependentInputs> {
        self.spec().mode
    }

    /// Place of an SDI connector among the inputs of the card, from 0.
    pub fn device_number(self, connector: u8) -> Option<u16> {
        self.spec()
            .connectors
            .iter()
            .position(|&candidate| candidate == connector)
            .and_then(|index| u16::try_from(index).ok())
    }

    pub fn supports(self, format: &VideoFormat) -> bool {
        let rate = format.frame_rate;
        let is_hd = format.resolution.height <= 1080;
        let max_fps = if is_hd {
            Some(60)
        } else {
            self.spec().uhd_max_fps
        };
        max_fps.is_some_and(|max| rate.num <= max * rate.den)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_connectors_in_sdk_order() {
        let numbers = |card: DecklinkCard| {
            (1..=9)
                .map_while(|connector| card.device_number(connector))
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers(DecklinkCard::Duo2), [0, 2, 1, 3]);
        assert_eq!(numbers(DecklinkCard::Quad2), [0, 4, 1, 5, 2, 6, 3, 7]);
        assert_eq!(numbers(DecklinkCard::EightKProG2), [0, 2, 1, 3]);
        assert_eq!(numbers(DecklinkCard::MiniRecorderHd), [0]);
        assert_eq!(DecklinkCard::Duo2.device_number(0), None);
    }

    #[test]
    fn limits_the_picture_to_what_each_card_takes() {
        let cases = [
            (DecklinkCard::Duo2, "1080p60", true),
            (DecklinkCard::Duo2, "2160p2398", false),
            (DecklinkCard::Quad2, "1080i5994", true),
            (DecklinkCard::Quad2, "2160p30", false),
            (DecklinkCard::EightKPro, "2160p5994", true),
            (DecklinkCard::FourKExtreme12G, "2160p60", true),
            (DecklinkCard::Sdi4K, "2160p30", true),
            (DecklinkCard::Sdi4K, "2160p50", false),
            (DecklinkCard::MiniRecorderHd, "720p60", true),
        ];
        for (card, format, expected) in cases {
            let parsed: VideoFormat = format.parse().unwrap();
            assert_eq!(card.supports(&parsed), expected, "{card:?} {format}");
        }
    }
}
