use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Upper bound on configurable per-stream delay (10 s) to keep the delay line bounded.
pub const MAX_DELAY_MS: u32 = 10_000;

/// Independent configurable audio and video delays for a program (milliseconds).
///
/// Applied by the engine to *encoded* access units, so 10 s of 1080p59.94 costs
/// megabytes (6 Mbps x 10 s = 7.5 MB) instead of the 1.8 GB raw frames would need.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelayConfig {
    #[serde(default)]
    pub video_ms: u32,
    #[serde(default)]
    pub audio_ms: u32,
}

impl DelayConfig {
    /// Relative A/V shift; positive delays audio relative to video.
    pub fn net_av_offset_ms(self) -> i64 {
        i64::from(self.audio_ms) - i64::from(self.video_ms)
    }
}

/// Validates independent video and audio delays against the delay-line bound.
pub fn validate_delays(cfg: DelayConfig) -> Result<(), CoreError> {
    for (stream, delay_ms) in [("video", cfg.video_ms), ("audio", cfg.audio_ms)] {
        if delay_ms > MAX_DELAY_MS {
            return Err(CoreError::InvalidDelayMs {
                stream,
                delay_ms,
                max_ms: MAX_DELAY_MS,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_delays_up_to_the_bound_and_rejects_beyond() {
        let cases = [
            (0, 0, None),
            (MAX_DELAY_MS, MAX_DELAY_MS, None),
            (MAX_DELAY_MS + 1, 0, Some("video")),
            (0, MAX_DELAY_MS + 1, Some("audio")),
        ];
        for (video_ms, audio_ms, rejected) in cases {
            let actual = match validate_delays(DelayConfig { video_ms, audio_ms }) {
                Err(CoreError::InvalidDelayMs { stream, .. }) => Some(stream),
                _ => None,
            };
            assert_eq!(actual, rejected);
        }
    }

    #[test]
    fn reports_signed_relative_offset() {
        let delays = DelayConfig {
            video_ms: 120,
            audio_ms: 45,
        };
        assert_eq!(delays.net_av_offset_ms(), -75);
    }
}
