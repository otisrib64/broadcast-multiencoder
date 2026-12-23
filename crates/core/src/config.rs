use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

const SUPPORTED_CONFIG_VERSION: u32 = 1;
const MAX_DISCRETE_CHANNELS: u16 = 64;
const BACKOFF_JITTER: f64 = 0.2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramConfig {
    pub config_version: u32,
    pub program: ProgramMeta,
    pub input: InputConfig,
    #[serde(default)]
    pub channels: BTreeMap<u16, String>,
    pub contingency: ContingencyConfig,
    pub video_profiles: BTreeMap<String, VideoProfile>,
    pub destinations: Vec<DestinationConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramMeta {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Srt,
    Decklink,
    Ndi,
    St2110,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputConfig {
    #[serde(rename = "type")]
    pub input_type: InputType,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub port_env: Option<String>,
    #[serde(default = "default_latency_ms")]
    pub latency_ms: u32,
    pub video: InputVideoConfig,
    #[serde(default)]
    pub audio_map: Vec<AudioMapEntry>,
}

fn default_latency_ms() -> u32 {
    200
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorSpace {
    #[serde(rename = "bt709-limited", alias = "sdr-bt709")]
    Bt709Limited,
    #[serde(rename = "bt2100-hlg", alias = "hdr-hlg")]
    HdrHlg,
    #[serde(rename = "bt2100-pq", alias = "hdr-pq")]
    HdrPq,
}

impl ColorSpace {
    pub fn is_hdr(self) -> bool {
        matches!(self, Self::HdrHlg | Self::HdrPq)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bt709Limited => "bt709-limited",
            Self::HdrHlg => "bt2100-hlg",
            Self::HdrPq => "bt2100-pq",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputVideoConfig {
    pub format: String,
    #[serde(default)]
    pub field_order: Option<String>,
    pub color: ColorSpace,
}

impl InputVideoConfig {
    pub fn is_interlaced(&self) -> bool {
        self.format.to_ascii_lowercase().contains("1080i")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMapEntry {
    pub track: u16,
    pub channel: u16,
    pub to: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryMode {
    Automatic,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContingencyConfig {
    pub slate: String,
    pub failover_confirm_ms: u64,
    pub recovery_confirm_ms: u64,
    pub recovery: RecoveryMode,
    pub audio: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    Nvenc,
    X264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterlacePolicy {
    Preserve,
    Deinterlace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoProfile {
    pub codec: VideoCodec,
    pub encoder: VideoEncoder,
    pub resolution: String,
    pub fps: String,
    pub interlaced: InterlacePolicy,
    pub rate_control: String,
    pub bitrate_kbps: u32,
    pub gop_frames: u32,
    pub preset: String,
    pub tune: String,
    #[serde(default)]
    pub bframes: u8,
    #[serde(default)]
    pub lookahead: u8,
    #[serde(default)]
    pub output_color: Option<ColorSpace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationProtocol {
    Rtmp,
    Ertmp,
    Srt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DestinationConfig {
    pub id: String,
    pub protocol: DestinationProtocol,
    pub url_env: String,
    #[serde(default)]
    pub key_env: Option<String>,
    #[serde(default)]
    pub passphrase_env: Option<String>,
    pub video_profile: String,
    #[serde(default)]
    pub audio_format: Option<String>,
    #[serde(default)]
    pub tracks: Vec<AudioTrackMix>,
    #[serde(default)]
    pub reconnect: Option<ReconnectPolicy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrackMix {
    pub name: String,
    pub codec: String,
    pub bitrate_kbps: u32,
    #[serde(rename = "L", default)]
    pub left: Vec<ChannelContribution>,
    #[serde(rename = "R", default)]
    pub right: Vec<ChannelContribution>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelContribution {
    pub channel: u16,
    pub gain_db: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

/// Computes exponential reconnect backoff with cap and ±20% jitter.
/// `jitter_unit` is in `[0.0, 1.0]` (`0.5` yields zero jitter).
pub fn next_backoff_ms(policy: ReconnectPolicy, attempt: u32, jitter_unit: f64) -> u64 {
    let shift = attempt.saturating_sub(1).min(20);
    let factor = 1u64 << shift;
    let base = policy
        .initial_backoff_ms
        .saturating_mul(factor)
        .min(policy.max_backoff_ms);
    let clamped = jitter_unit.clamp(0.0, 1.0);
    let multiplier = 1.0 - BACKOFF_JITTER + 2.0 * BACKOFF_JITTER * clamped;
    (base as f64 * multiplier).round() as u64
}

fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_uppercase() || first == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn validate_env_var(field: &str, value: &str) -> Result<(), CoreError> {
    if is_valid_env_var_name(value) {
        return Ok(());
    }
    Err(CoreError::InvalidEnvVarRef {
        field: field.to_string(),
    })
}

fn validate_channel(channel: u16) -> Result<(), CoreError> {
    if (1..=MAX_DISCRETE_CHANNELS).contains(&channel) {
        return Ok(());
    }
    Err(CoreError::InvalidChannelNumber {
        channel,
        max: MAX_DISCRETE_CHANNELS,
    })
}

impl ProgramConfig {
    /// Parses and validates a program YAML string at the boundary (parse, don't validate).
    pub fn from_yaml_str(raw: &str) -> Result<Self, CoreError> {
        let cfg: Self =
            serde_yaml_ng::from_str(raw).map_err(|e| CoreError::YamlParse(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Reads, parses, and validates a program YAML file from disk.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path_ref = path.as_ref();
        let raw = fs::read_to_string(path_ref).map_err(|e| CoreError::Io {
            path: path_ref.display().to_string(),
            message: e.to_string(),
        })?;
        Self::from_yaml_str(&raw)
    }

    fn validate(&self) -> Result<(), CoreError> {
        if self.config_version != SUPPORTED_CONFIG_VERSION {
            return Err(CoreError::UnsupportedConfigVersion(self.config_version));
        }
        if self.input.video.is_interlaced() && self.input.video.color.is_hdr() {
            return Err(CoreError::ProhibitedInterlacedHdr {
                format: self.input.video.format.clone(),
                color: self.input.video.color.as_str().to_string(),
            });
        }
        if let Some(port_env) = &self.input.port_env {
            validate_env_var("input.port_env", port_env)?;
        }
        for entry in &self.input.audio_map {
            validate_channel(entry.to)?;
        }
        for &ch in self.channels.keys() {
            validate_channel(ch)?;
        }
        if self.destinations.is_empty() {
            return Err(CoreError::EmptyDestinations);
        }
        self.validate_destinations()
    }

    fn validate_destinations(&self) -> Result<(), CoreError> {
        let mut seen_ids = HashSet::with_capacity(self.destinations.len());
        for dest in &self.destinations {
            if !seen_ids.insert(dest.id.as_str()) {
                return Err(CoreError::DuplicateDestinationId(dest.id.clone()));
            }
            let Some(profile) = self.video_profiles.get(&dest.video_profile) else {
                return Err(CoreError::UnknownVideoProfile {
                    destination: dest.id.clone(),
                    profile: dest.video_profile.clone(),
                });
            };
            let effective_color = profile.output_color.unwrap_or(self.input.video.color);
            if dest.protocol == DestinationProtocol::Rtmp && effective_color.is_hdr() {
                return Err(CoreError::ProhibitedClassicRtmpHdr {
                    destination: dest.id.clone(),
                    color: effective_color.as_str().to_string(),
                });
            }
            self.validate_destination_fields(dest)?;
        }
        Ok(())
    }

    fn validate_destination_fields(&self, dest: &DestinationConfig) -> Result<(), CoreError> {
        validate_env_var(&format!("destinations.{}.url_env", dest.id), &dest.url_env)?;
        if let Some(key_env) = &dest.key_env {
            validate_env_var(&format!("destinations.{}.key_env", dest.id), key_env)?;
        }
        if let Some(pass_env) = &dest.passphrase_env {
            validate_env_var(
                &format!("destinations.{}.passphrase_env", dest.id),
                pass_env,
            )?;
        }
        if let Some(reconnect) = dest.reconnect {
            if reconnect.initial_backoff_ms == 0
                || reconnect.initial_backoff_ms > reconnect.max_backoff_ms
            {
                return Err(CoreError::InvalidBackoffRange {
                    destination: dest.id.clone(),
                    initial_ms: reconnect.initial_backoff_ms,
                    max_ms: reconnect.max_backoff_ms,
                });
            }
        }
        for track in &dest.tracks {
            for contrib in track.left.iter().chain(track.right.iter()) {
                validate_channel(contrib.channel)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_YAML: &str = include_str!("../../../config/examples/program-example.yaml");

    #[test]
    fn parses_repository_program_example_yaml() {
        let cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML)
            .expect("repository program-example.yaml must stay valid");
        assert_eq!(cfg.config_version, 1);
        assert_eq!(cfg.program.id, "pgm1");
        assert_eq!(cfg.destinations.len(), 3);
        assert!(cfg.video_profiles.contains_key("hd-6m"));
    }

    #[test]
    fn rejects_interlaced_hdr_per_bt2100() {
        let yaml = EXAMPLE_YAML.replace("bt709-limited", "bt2100-hlg");
        let err = ProgramConfig::from_yaml_str(&yaml).expect_err("1080i + HDR must be rejected");
        assert!(matches!(err, CoreError::ProhibitedInterlacedHdr { .. }));
    }

    #[test]
    fn rejects_classic_rtmp_with_hdr_output() {
        let yaml = EXAMPLE_YAML
            .replace("1080i5994", "1080p5994")
            .replace("bt709-limited", "bt2100-pq");
        let err = ProgramConfig::from_yaml_str(&yaml).expect_err("classic RTMP + HDR must fail");
        assert!(matches!(err, CoreError::ProhibitedClassicRtmpHdr { .. }));
    }

    #[test]
    fn rejects_literal_secret_in_env_var_field() {
        let yaml = EXAMPLE_YAML.replace("PGM1_RTMP_A_KEY", "super-secret-stream-key");
        let err = ProgramConfig::from_yaml_str(&yaml).expect_err("literal secret must fail");
        assert!(matches!(err, CoreError::InvalidEnvVarRef { .. }));
    }

    #[test]
    fn rejects_unknown_video_profile() {
        let yaml = EXAMPLE_YAML.replace("video_profile: hd-6m", "video_profile: nonexistent");
        let err = ProgramConfig::from_yaml_str(&yaml).expect_err("unknown profile must fail");
        assert!(matches!(err, CoreError::UnknownVideoProfile { .. }));
    }

    #[test]
    fn rejects_invalid_backoff_range() {
        let yaml = EXAMPLE_YAML.replace(
            "initial_backoff_ms: 1000, max_backoff_ms: 30000",
            "initial_backoff_ms: 50000, max_backoff_ms: 1000",
        );
        let err = ProgramConfig::from_yaml_str(&yaml).expect_err("inverted backoff must fail");
        assert!(matches!(err, CoreError::InvalidBackoffRange { .. }));
    }

    #[test]
    fn computes_exponential_backoff_with_cap_and_jitter() {
        let policy = ReconnectPolicy {
            initial_backoff_ms: 1000,
            max_backoff_ms: 30_000,
        };
        let cases = [
            (1, 0.5, 1000),
            (2, 0.5, 2000),
            (3, 0.5, 4000),
            (6, 0.5, 30_000),
            (20, 0.5, 30_000),
            (1, 0.0, 800),
            (1, 1.0, 1200),
        ];
        for (attempt, jitter, expected) in cases {
            assert_eq!(next_backoff_ms(policy, attempt, jitter), expected);
        }
    }
}
