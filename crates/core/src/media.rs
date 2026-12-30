//! Typed media formats parsed at the YAML boundary (`1080i5994`, `60000/1001`, `1920x1080`).
//!
//! Used by `ProgramConfig` during validation and by `bme-engine` when matching capture caps
//! and configuring encoders. Broadcast names encode *field* rate for interlaced formats (two
//! alternating half-height fields per full frame); `VideoFormat` always stores full-frame rate.
//! Encoders use 4:2:0 chroma subsampling (half color resolution on both axes), so dimensions
//! must be even.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const MAX_WIDTH: u32 = 7680;
const MAX_HEIGHT: u32 = 4320;
const MAX_FPS: u32 = 120;

/// Exact rational frame rate (full frames per second, never fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FrameRate {
    /// Numerator (frames per `den` seconds).
    pub num: u32,
    /// Denominator (must be non-zero).
    pub den: u32,
}

impl FrameRate {
    /// Constructs a rational rate without normalizing or checking `den > 0`.
    pub const fn new(num: u32, den: u32) -> Self {
        Self { num, den }
    }

    fn halved(self) -> Self {
        if self.num.is_multiple_of(2) {
            return Self::new(self.num / 2, self.den);
        }
        Self::new(self.num, self.den * 2)
    }
}

impl FromStr for FrameRate {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let (num, den) = raw.split_once('/').unwrap_or((raw, "1"));
        let parsed = num.trim().parse::<u32>().ok().zip(den.trim().parse().ok());
        match parsed {
            Some((num, den)) if den > 0 && num >= den && num / den <= MAX_FPS => {
                Ok(Self { num, den })
            }
            _ => Err(format!(
                "invalid frame rate '{raw}': expected N or N/D in 1..={MAX_FPS} fps"
            )),
        }
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// Even-dimension raster size (4:2:0 chroma requires even width and height).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Resolution {
    /// Active pixels per line (even, `16..=7680`).
    pub width: u32,
    /// Active lines per frame (even, `16..=4320`).
    pub height: u32,
}

impl FromStr for Resolution {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let parsed = raw
            .split_once('x')
            .and_then(|(w, h)| w.parse::<u32>().ok().zip(h.parse::<u32>().ok()));
        match parsed {
            Some((width, height))
                if (16..=MAX_WIDTH).contains(&width)
                    && (16..=MAX_HEIGHT).contains(&height)
                    && width % 2 == 0
                    && height % 2 == 0 =>
            {
                Ok(Self { width, height })
            }
            _ => Err(format!(
                "invalid resolution '{raw}': expected even WxH up to {MAX_WIDTH}x{MAX_HEIGHT}"
            )),
        }
    }
}

impl fmt::Display for Resolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Broadcast raster name such as `1080i5994`. For interlaced names the trailing
/// number is the field rate, so `frame_rate` is half of it (`1080i5994` = 30000/1001).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VideoFormat {
    name: String,
    /// Full-frame pixel dimensions.
    pub resolution: Resolution,
    /// `true` for interlaced formats (only `1080i50`, `1080i5994`, and `1080i60` are accepted).
    pub interlaced: bool,
    /// Full frames per second (half the named field rate when `interlaced` is `true`).
    pub frame_rate: FrameRate,
}

/// Maps broadcast rate suffixes; `2398`, `2997`, and `5994` are NTSC `N*1000/1001` rates.
fn nominal_rate(digits: &str) -> Option<FrameRate> {
    Some(match digits {
        "2398" => FrameRate::new(24_000, 1001),
        "24" => FrameRate::new(24, 1),
        "25" => FrameRate::new(25, 1),
        "2997" => FrameRate::new(30_000, 1001),
        "30" => FrameRate::new(30, 1),
        "50" => FrameRate::new(50, 1),
        "5994" => FrameRate::new(60_000, 1001),
        "60" => FrameRate::new(60, 1),
        _ => return None,
    })
}

impl FromStr for VideoFormat {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let invalid =
            || format!("invalid video format '{raw}': expected e.g. 1080p5994 or 1080i50");
        let scan_at = raw.find(['i', 'p']).ok_or_else(invalid)?;
        let (lines, rest) = raw.split_at(scan_at);
        let interlaced = rest.starts_with('i');
        let rate = nominal_rate(&rest[1..]).ok_or_else(invalid)?;
        let resolution = match lines {
            "720" => Resolution {
                width: 1280,
                height: 720,
            },
            "1080" => Resolution {
                width: 1920,
                height: 1080,
            },
            "2160" => Resolution {
                width: 3840,
                height: 2160,
            },
            _ => return Err(invalid()),
        };
        let is_known_interlaced_raster =
            lines == "1080" && matches!(&rest[1..], "50" | "5994" | "60");
        if interlaced && !is_known_interlaced_raster {
            return Err(invalid());
        }
        Ok(Self {
            name: raw.to_string(),
            resolution,
            interlaced,
            frame_rate: if interlaced { rate.halved() } else { rate },
        })
    }
}

impl fmt::Display for VideoFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

macro_rules! string_serde {
    ($($ty:ty),+) => {$(
        impl TryFrom<String> for $ty {
            type Error = String;
            fn try_from(raw: String) -> Result<Self, String> {
                raw.parse()
            }
        }
        impl From<$ty> for String {
            fn from(value: $ty) -> Self {
                value.to_string()
            }
        }
    )+};
}
string_serde!(FrameRate, Resolution, VideoFormat);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_broadcast_formats_with_frame_rate_not_field_rate() {
        let cases = [
            ("1080p5994", false, FrameRate::new(60_000, 1001)),
            ("1080i5994", true, FrameRate::new(30_000, 1001)),
            ("1080i50", true, FrameRate::new(25, 1)),
            ("720p50", false, FrameRate::new(50, 1)),
        ];
        for (raw, interlaced, rate) in cases {
            let format: VideoFormat = raw.parse().expect(raw);
            assert_eq!((format.interlaced, format.frame_rate), (interlaced, rate));
            assert_eq!(format.to_string(), raw);
        }
    }

    #[test]
    fn rejects_malformed_media_descriptors() {
        for raw in [
            "",
            "1080",
            "1080x5994",
            "720i5994",
            "1080p61",
            "1080i2997",
            "480i5994",
        ] {
            assert!(raw.parse::<VideoFormat>().is_err(), "{raw}");
        }
        for raw in ["", "0", "60/0", "1000", "1/2", "a/b"] {
            assert!(raw.parse::<FrameRate>().is_err(), "{raw}");
        }
        for raw in ["", "1920", "1921x1080", "0x0", "99999x1080"] {
            assert!(raw.parse::<Resolution>().is_err(), "{raw}");
        }
    }
}
