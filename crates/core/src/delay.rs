use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Upper bound on configurable per-stream delay (10 s) to prevent unbounded buffer OOM.
pub const MAX_DELAY_MS: u32 = 10_000;
/// Extra queue capacity added above the configured delay to absorb live jitter.
pub const DELAY_QUEUE_HEADROOM_MS: u32 = 500;
const NS_PER_MS: u64 = 1_000_000;

/// Independent configurable audio and video delays for a program (milliseconds).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelayConfig {
    #[serde(default)]
    pub video_ms: u32,
    #[serde(default)]
    pub audio_ms: u32,
}

/// Validated delay plan translated into GStreamer queue parameters (nanoseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelayPlan {
    pub video_ms: u32,
    pub audio_ms: u32,
    pub video_min_threshold_ns: u64,
    pub video_max_queue_ns: u64,
    pub audio_min_threshold_ns: u64,
    pub audio_max_queue_ns: u64,
    /// Effective A/V relative shift (`audio_ms - video_ms`); positive delays audio relative to video.
    pub net_av_offset_ms: i64,
}

/// Validates independent video and audio delays and computes bounded queue sizing.
pub fn validate_delays(cfg: DelayConfig) -> Result<DelayPlan, CoreError> {
    if cfg.video_ms > MAX_DELAY_MS {
        return Err(CoreError::InvalidDelayMs {
            stream: "video",
            delay_ms: cfg.video_ms,
            max_ms: MAX_DELAY_MS,
        });
    }
    if cfg.audio_ms > MAX_DELAY_MS {
        return Err(CoreError::InvalidDelayMs {
            stream: "audio",
            delay_ms: cfg.audio_ms,
            max_ms: MAX_DELAY_MS,
        });
    }

    let video_min = u64::from(cfg.video_ms) * NS_PER_MS;
    let audio_min = u64::from(cfg.audio_ms) * NS_PER_MS;
    let headroom = u64::from(DELAY_QUEUE_HEADROOM_MS) * NS_PER_MS;

    Ok(DelayPlan {
        video_ms: cfg.video_ms,
        audio_ms: cfg.audio_ms,
        video_min_threshold_ns: video_min,
        video_max_queue_ns: video_min + headroom,
        audio_min_threshold_ns: audio_min,
        audio_max_queue_ns: audio_min + headroom,
        net_av_offset_ms: i64::from(cfg.audio_ms) - i64::from(cfg.video_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_bounded_queue_nanoseconds_for_valid_delays() {
        let cases = [
            (0, 0, 0, 500_000_000, 0, 500_000_000, 0),
            (120, 0, 120_000_000, 620_000_000, 0, 500_000_000, -120),
            (0, 45, 0, 500_000_000, 45_000_000, 545_000_000, 45),
            (
                100,
                250,
                100_000_000,
                600_000_000,
                250_000_000,
                750_000_000,
                150,
            ),
            (
                MAX_DELAY_MS,
                MAX_DELAY_MS,
                10_000_000_000,
                10_500_000_000,
                10_000_000_000,
                10_500_000_000,
                0,
            ),
        ];

        for (v_ms, a_ms, v_min, v_max, a_min, a_max, offset) in cases {
            let plan = validate_delays(DelayConfig {
                video_ms: v_ms,
                audio_ms: a_ms,
            })
            .expect("valid delay config");
            assert_eq!(plan.video_min_threshold_ns, v_min);
            assert_eq!(plan.video_max_queue_ns, v_max);
            assert_eq!(plan.audio_min_threshold_ns, a_min);
            assert_eq!(plan.audio_max_queue_ns, a_max);
            assert_eq!(plan.net_av_offset_ms, offset);
        }
    }

    #[test]
    fn rejects_delays_exceeding_upper_bound() {
        let video_err = validate_delays(DelayConfig {
            video_ms: MAX_DELAY_MS + 1,
            audio_ms: 0,
        })
        .expect_err("excessive video delay must fail");
        assert_eq!(
            video_err,
            CoreError::InvalidDelayMs {
                stream: "video",
                delay_ms: MAX_DELAY_MS + 1,
                max_ms: MAX_DELAY_MS,
            }
        );

        let audio_err = validate_delays(DelayConfig {
            video_ms: 0,
            audio_ms: MAX_DELAY_MS + 50,
        })
        .expect_err("excessive audio delay must fail");
        assert_eq!(
            audio_err,
            CoreError::InvalidDelayMs {
                stream: "audio",
                delay_ms: MAX_DELAY_MS + 50,
                max_ms: MAX_DELAY_MS,
            }
        );
    }
}
