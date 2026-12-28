use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contracts::{validate_gain_db, MAX_DISCRETE_CHANNELS};
use crate::decklink::DecklinkCard;
use crate::delay::{validate_delays, DelayConfig, OutputBufferConfig};
use crate::error::CoreError;
use crate::media::{FrameRate, Resolution, VideoFormat};

const SUPPORTED_CONFIG_VERSION: u32 = 1;
const MIN_VBV_BUFFER_MS: u32 = 100;
const MAX_VBV_BUFFER_MS: u32 = 10_000;
const DEFAULT_STEREO_AUDIO_KBPS: u32 = 192;
const BACKOFF_JITTER: f64 = 0.2;
const MIN_CONFIRM_MS: u64 = 100;
const MAX_CONFIRM_MS: u64 = 60_000;
const MAX_GOP_FRAMES: u32 = 600;
const MAX_INPUT_LATENCY_MS: u32 = 10_000;
/// Decoding 1080i takes up to 66 ms; decoded frames beyond a second would not fit the queue.
const INPUT_RESERVE_MS: std::ops::RangeInclusive<u32> = 100..=1_000;
const MAX_VIDEO_BITRATE_KBPS: u32 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramConfig {
    pub config_version: u32,
    pub program: ProgramMeta,
    pub input: InputConfig,
    #[serde(default)]
    pub channels: BTreeMap<u16, String>,
    #[serde(default)]
    pub delays: DelayConfig,
    #[serde(default)]
    pub output_buffer: OutputBufferConfig,
    pub contingency: ContingencyConfig,
    pub video_profiles: BTreeMap<String, VideoProfile>,
    pub destinations: Vec<DestinationConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct InputConfig {
    #[serde(rename = "type")]
    pub input_type: InputType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_number: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<DecklinkCard>,
    /// SDI number printed on the card, instead of `device_number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<u8>,
    /// Puts the card in the mode where every connector is an input. The card keeps it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub apply_card_profile: bool,
    #[serde(default)]
    pub mode: SrtMode,
    /// UDP port for `mode: listener`.
    #[serde(default)]
    pub port_env: Option<String>,
    /// Remote `srt://` URL for `mode: caller`.
    #[serde(default)]
    pub url_env: Option<String>,
    /// SRT AES passphrase. Without it, anyone reaching the port can feed the program.
    #[serde(default)]
    pub passphrase_env: Option<String>,
    #[serde(default = "default_latency_ms")]
    pub latency_ms: u32,
    /// How late a frame may arrive and still go on air. It adds latency only while something is
    /// missing, or with the output buffer on.
    #[serde(default = "default_reserve_ms")]
    pub reserve_ms: u32,
    pub video: InputVideoConfig,
    #[serde(default)]
    pub audio_map: Vec<AudioMapEntry>,
}

impl InputConfig {
    /// Device number, given directly or as the place of the connector in the card.
    pub fn decklink_device(&self) -> Option<u16> {
        self.device_number
            .or_else(|| self.card?.device_number(self.connector?))
    }

    fn has_decklink_fields(&self) -> bool {
        self.device_number.is_some()
            || self.card.is_some()
            || self.connector.is_some()
            || self.apply_card_profile
    }

    fn validate_decklink(&self) -> Result<(), CoreError> {
        let invalid = |field, reason: String| Err(CoreError::invalid_field(field, reason));
        if self.device_number.is_some() == self.connector.is_some() {
            return invalid(
                "input.device_number",
                "DeckLink needs either device_number or card with connector".into(),
            );
        }
        if self.decklink_device().is_none() {
            return invalid(
                "input.connector",
                "needs card, and an SDI input that this card has".into(),
            );
        }
        if let Some(card) = self.card.filter(|card| !card.supports(&self.video.format)) {
            return invalid(
                "input.video.format",
                format!("{card:?} does not capture {}", self.video.format),
            );
        }
        if self.video.is_interlaced() && self.video.field_order == FieldOrder::Bff {
            return invalid(
                "input.video.field_order",
                "HD over SDI is always tff".into(),
            );
        }
        let has_card_profile = self
            .card
            .and_then(DecklinkCard::independent_inputs)
            .is_some();
        if self.apply_card_profile && !has_card_profile {
            return invalid(
                "input.apply_card_profile",
                "needs a card with more than one mode".into(),
            );
        }
        let is_embedded = |entry: &AudioMapEntry| entry.track == 0 && entry.channel < 16;
        if !self.audio_map.iter().all(is_embedded) {
            return invalid(
                "input.audio_map",
                "DeckLink uses track 0 and channels 0..=15".into(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SrtMode {
    #[default]
    Listener,
    Caller,
}

fn default_latency_ms() -> u32 {
    crate::srt_uri::DEFAULT_SRT_LATENCY_MS
}

fn default_reserve_ms() -> u32 {
    150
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
#[serde(deny_unknown_fields)]
pub struct InputVideoConfig {
    pub format: VideoFormat,
    #[serde(default)]
    pub field_order: FieldOrder,
    pub color: ColorSpace,
}

/// Field dominance of interlaced input; 1080-line broadcast is top field first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldOrder {
    #[default]
    Tff,
    Bff,
}

impl InputVideoConfig {
    pub fn is_interlaced(&self) -> bool {
        self.format.interlaced
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMapEntry {
    /// Zero-based position among the program's audio PIDs in ascending PID order.
    pub track: u16,
    /// Zero-based channel inside the track.
    pub channel: u16,
    /// One-based discrete program channel.
    pub to: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryMode {
    Automatic,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContingencyConfig {
    #[serde(default = "default_freeze")]
    pub freeze: Option<FreezeConfig>,
    /// PNG shown while the input is lost; black when absent.
    #[serde(default)]
    pub slate: Option<String>,
    pub failover_confirm_ms: u64,
    pub recovery_confirm_ms: u64,
    pub recovery: RecoveryMode,
    #[serde(default)]
    pub audio: ContingencyAudio,
}

fn default_freeze() -> Option<FreezeConfig> {
    Some(FreezeConfig::default())
}

pub const FREEZE_HISTORY: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FreezeConfig {
    pub frame: usize,
    pub recovery_frames: usize,
}

impl Default for FreezeConfig {
    fn default() -> Self {
        Self {
            frame: 1,
            recovery_frames: 5,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyAudio {
    #[default]
    Preserve,
    Silence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    Nvenc,
    /// GPL; present only in the QA image.
    X264,
    /// BSD CPU encoder: progressive, constrained baseline. Zero-GPL fallback without a GPU.
    Openh264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterlacePolicy {
    Preserve,
    Deinterlace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateControlMode {
    Cbr,
    Vbr,
    Cqp,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromaSubsampling {
    #[default]
    Yuv420,
    Yuv422,
    Yuv444,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoProfile {
    pub codec: VideoCodec,
    pub encoder: VideoEncoder,
    pub resolution: Resolution,
    /// Output *frame* rate: 1080i59.94 is `30000/1001`.
    pub fps: FrameRate,
    pub interlaced: InterlacePolicy,
    #[serde(default)]
    pub chroma: ChromaSubsampling,
    pub rate_control: RateControlMode,
    pub bitrate_kbps: u32,
    #[serde(default)]
    pub vbv_buffer_ms: Option<u32>,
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

impl DestinationProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtmp => "rtmp",
            Self::Ertmp => "ertmp",
            Self::Srt => "srt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub audio_format: Option<AudioLayout>,
    #[serde(default)]
    pub transport_bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub tracks: Vec<AudioTrackMix>,
    #[serde(default)]
    pub reconnect: Option<ReconnectPolicy>,
}

/// Discrete multichannel layout: stereo AAC PID `k` carries channels `2k-1, 2k`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioLayout {
    #[serde(rename = "aac-4x2")]
    Aac4x2,
    #[serde(rename = "aac-8x2")]
    Aac8x2,
}

impl AudioLayout {
    pub fn stereo_pairs(self) -> u16 {
        match self {
            Self::Aac4x2 => 4,
            Self::Aac8x2 => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Aac,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioTrackMix {
    pub name: String,
    pub codec: AudioCodec,
    pub bitrate_kbps: u32,
    #[serde(rename = "L", default)]
    pub left: Vec<ChannelContribution>,
    #[serde(rename = "R", default)]
    pub right: Vec<ChannelContribution>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelContribution {
    pub channel: u16,
    pub gain_db: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconnectPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 1_000,
            max_backoff_ms: 30_000,
        }
    }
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

fn min_transport_bitrate_kbps(video_kbps: u32, audio_kbps: u32) -> u32 {
    let elementary = u64::from(video_kbps) + u64::from(audio_kbps);
    // Reserve at least 5% MPEG-TS packetization, PAT/PMT/PCR, and null-packet CBR headroom.
    let required = (elementary.saturating_mul(105)).div_ceil(100);
    u32::try_from(required).unwrap_or(u32::MAX)
}

fn discrete_pair(index: u16) -> AudioTrackMix {
    let unity = |channel| {
        vec![ChannelContribution {
            channel,
            gain_db: 0.0,
        }]
    };
    AudioTrackMix {
        name: format!("ch{}-{}", 2 * index + 1, 2 * index + 2),
        codec: AudioCodec::Aac,
        bitrate_kbps: DEFAULT_STEREO_AUDIO_KBPS,
        left: unity(2 * index + 1),
        right: unity(2 * index + 2),
    }
}

impl ProgramConfig {
    /// Parses and validates a program YAML string at the boundary (parse, don't validate).
    pub fn from_yaml_str(raw: &str) -> Result<Self, CoreError> {
        // JSON object keys are strings, including numeric channel IDs.
        let cfg: Self = serde_json::from_str(raw)
            .or_else(|_| serde_yaml_ng::from_str(raw))
            .map_err(|e| CoreError::YamlParse(e.to_string()))?;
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

    /// Highest declared discrete audio channel index (minimum 2; expands up to 64).
    pub fn declared_channel_count(&self) -> u16 {
        let max_named = self.channels.keys().copied().max().unwrap_or(0);
        let max_mapped = self
            .input
            .audio_map
            .iter()
            .map(|entry| entry.to)
            .max()
            .unwrap_or(0);
        max_named.max(max_mapped).max(2)
    }

    /// Resolves a destination's audio into concrete stereo tracks:
    /// explicit `tracks`, else the discrete `audio_format` pairs, else channels 1-2.
    pub fn destination_tracks(&self, dest: &DestinationConfig) -> Vec<AudioTrackMix> {
        if !dest.tracks.is_empty() {
            return dest.tracks.clone();
        }
        let pairs = dest.audio_format.map_or(1, AudioLayout::stereo_pairs);
        (0..pairs).map(discrete_pair).collect()
    }

    /// Total elementary audio bitrate (kbps) carried by a destination.
    pub fn destination_audio_bitrate_kbps(&self, dest: &DestinationConfig) -> u32 {
        self.destination_tracks(dest)
            .iter()
            .fold(0, |total, track| total.saturating_add(track.bitrate_kbps))
    }

    /// Whether interlaced fields survive to the encoders. Mixed policies are rejected.
    pub fn output_interlaced(&self) -> bool {
        self.input.video.is_interlaced()
            && self
                .video_profiles
                .values()
                .all(|p| p.interlaced == InterlacePolicy::Preserve)
    }

    /// Frame rate at which the program is composed. Deinterlacing yields one frame per field.
    pub fn program_frame_rate(&self) -> FrameRate {
        let input = self.input.video.format.frame_rate;
        if self.input.video.is_interlaced() && !self.output_interlaced() {
            return FrameRate::new(input.num * 2, input.den);
        }
        input
    }

    fn validate(&self) -> Result<(), CoreError> {
        for id in std::iter::once(&self.program.id).chain(self.destinations.iter().map(|d| &d.id)) {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            {
                return Err(CoreError::invalid_field(
                    "id",
                    "expected letters, digits, hyphens or underscores",
                ));
            }
        }
        if self.config_version != SUPPORTED_CONFIG_VERSION {
            return Err(CoreError::UnsupportedConfigVersion(self.config_version));
        }
        if self.input.video.is_interlaced() && self.input.video.color.is_hdr() {
            return Err(CoreError::ProhibitedInterlacedHdr {
                format: self.input.video.format.to_string(),
                color: self.input.video.color.as_str().to_string(),
            });
        }
        validate_delays(self.delays)?;
        self.output_buffer.validate()?;
        self.validate_input()?;
        self.validate_contingency()?;
        for &ch in self.channels.keys() {
            validate_channel(ch)?;
        }
        self.validate_video_profiles()?;
        if self.destinations.is_empty() {
            return Err(CoreError::EmptyDestinations);
        }
        self.validate_destinations()
    }

    fn validate_input(&self) -> Result<(), CoreError> {
        let input = &self.input;
        if input.input_type == InputType::Decklink {
            input.validate_decklink()?;
        } else if input.has_decklink_fields() {
            return Err(CoreError::invalid_field(
                "input.type",
                "device_number, card, connector and apply_card_profile require DeckLink",
            ));
        }
        let env_refs = [
            ("input.port_env", &input.port_env),
            ("input.url_env", &input.url_env),
            ("input.passphrase_env", &input.passphrase_env),
        ];
        for (field, value) in env_refs {
            if let Some(name) = value {
                validate_env_var(field, name)?;
            }
        }
        let (required, present) = match input.mode {
            SrtMode::Listener => ("input.port_env", input.port_env.is_some()),
            SrtMode::Caller => ("input.url_env", input.url_env.is_some()),
        };
        if input.input_type == InputType::Srt && !present {
            return Err(CoreError::invalid_field(
                required,
                format!("required for SRT mode {:?}", input.mode),
            ));
        }
        if input.latency_ms > MAX_INPUT_LATENCY_MS {
            return Err(CoreError::invalid_field(
                "input.latency_ms",
                format!("must be in 0..={MAX_INPUT_LATENCY_MS}"),
            ));
        }
        if !INPUT_RESERVE_MS.contains(&input.reserve_ms) {
            return Err(CoreError::invalid_field(
                "input.reserve_ms",
                format!("must be in {INPUT_RESERVE_MS:?}"),
            ));
        }
        let mut routed = HashSet::with_capacity(input.audio_map.len());
        for entry in &input.audio_map {
            validate_channel(entry.to)?;
            if entry.track.max(entry.channel) >= MAX_DISCRETE_CHANNELS {
                return Err(CoreError::invalid_field(
                    "input.audio_map",
                    format!("track and channel must be below {MAX_DISCRETE_CHANNELS}"),
                ));
            }
            if !routed.insert(entry.to) {
                return Err(CoreError::invalid_field(
                    "input.audio_map",
                    format!("program channel {} is mapped twice", entry.to),
                ));
            }
        }
        Ok(())
    }

    fn validate_contingency(&self) -> Result<(), CoreError> {
        let contingency = &self.contingency;
        if let Some(freeze) = contingency.freeze {
            for (field, value) in [
                ("contingency.freeze.frame", freeze.frame),
                ("contingency.freeze.recovery_frames", freeze.recovery_frames),
            ] {
                if !(1..=FREEZE_HISTORY).contains(&value) {
                    return Err(CoreError::invalid_field(
                        field,
                        format!("must be in 1..={FREEZE_HISTORY}"),
                    ));
                }
            }
        }
        let confirmations = [
            (
                "contingency.failover_confirm_ms",
                contingency.failover_confirm_ms,
            ),
            (
                "contingency.recovery_confirm_ms",
                contingency.recovery_confirm_ms,
            ),
        ];
        for (field, value) in confirmations {
            if !(MIN_CONFIRM_MS..=MAX_CONFIRM_MS).contains(&value) {
                return Err(CoreError::invalid_field(
                    field,
                    format!("{value} must be in {MIN_CONFIRM_MS}..={MAX_CONFIRM_MS} ms"),
                ));
            }
        }
        Ok(())
    }

    fn validate_profile_raster(&self, name: &str, profile: &VideoProfile) -> Result<(), CoreError> {
        let reject = |field: &str, reason: String| {
            Err(CoreError::invalid_field(
                format!("video_profiles.{name}.{field}"),
                reason,
            ))
        };
        if !(1..=MAX_GOP_FRAMES).contains(&profile.gop_frames) {
            return reject("gop_frames", format!("must be in 1..={MAX_GOP_FRAMES}"));
        }
        if !self.input.video.is_interlaced() {
            return Ok(());
        }
        let first_policy = self.video_profiles.values().next().map(|p| p.interlaced);
        if first_policy != Some(profile.interlaced) {
            return reject("interlaced", "all profiles must share one policy".into());
        }
        if profile.interlaced == InterlacePolicy::Deinterlace {
            return Ok(());
        }
        // Measured on an RTX 4070 Ti: the GPU has no field encoding, and GStreamer then weaves both
        // fields into progressive frames without any error.
        if profile.encoder != VideoEncoder::X264 {
            return reject(
                "interlaced",
                format!(
                    "{:?} cannot encode interlaced video: use `deinterlace`",
                    profile.encoder
                ),
            );
        }
        let format = &self.input.video.format;
        if profile.fps != format.frame_rate || profile.resolution != format.resolution {
            return reject(
                "fps/resolution",
                format!(
                    "preserving {format} requires {} at {} frames/s (fields cannot be scaled)",
                    format.resolution, format.frame_rate
                ),
            );
        }
        Ok(())
    }

    fn validate_video_profiles(&self) -> Result<(), CoreError> {
        for (name, profile) in &self.video_profiles {
            if !(1..=MAX_VIDEO_BITRATE_KBPS).contains(&profile.bitrate_kbps) {
                return Err(CoreError::InvalidBitrate {
                    profile: name.clone(),
                    bitrate_kbps: profile.bitrate_kbps,
                });
            }
            self.validate_profile_raster(name, profile)?;
            if let Some(vbv_ms) = profile.vbv_buffer_ms {
                if !(MIN_VBV_BUFFER_MS..=MAX_VBV_BUFFER_MS).contains(&vbv_ms) {
                    return Err(CoreError::InvalidVbvBufferMs {
                        profile: name.clone(),
                        vbv_buffer_ms: vbv_ms,
                    });
                }
            }
        }
        Ok(())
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
            if dest.protocol == DestinationProtocol::Rtmp && profile.codec != VideoCodec::H264 {
                return Err(CoreError::invalid_field(
                    format!("destinations.{}.video_profile", dest.id),
                    "classic RTMP carries H.264 only; use the ertmp protocol",
                ));
            }
            self.validate_transport_bitrate(dest, profile)?;
            self.validate_destination_fields(dest)?;
        }
        Ok(())
    }

    fn validate_transport_bitrate(
        &self,
        dest: &DestinationConfig,
        profile: &VideoProfile,
    ) -> Result<(), CoreError> {
        let Some(transport_kbps) = dest.transport_bitrate_kbps else {
            return Ok(());
        };
        if dest.protocol != DestinationProtocol::Srt {
            return Err(CoreError::UnsupportedTransportBitrate {
                destination: dest.id.clone(),
                protocol: dest.protocol.as_str().to_string(),
            });
        }
        let audio_kbps = self.destination_audio_bitrate_kbps(dest);
        let min_required = min_transport_bitrate_kbps(profile.bitrate_kbps, audio_kbps);
        if transport_kbps < min_required {
            return Err(CoreError::TransportBitrateTooLow {
                destination: dest.id.clone(),
                transport_kbps,
                min_required_kbps: min_required,
            });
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
        self.validate_destination_audio(dest)
    }

    fn validate_destination_audio(&self, dest: &DestinationConfig) -> Result<(), CoreError> {
        let field = format!("destinations.{}.tracks", dest.id);
        if dest.audio_format.is_some() && !dest.tracks.is_empty() {
            return Err(CoreError::invalid_field(
                field,
                "choose either tracks or audio_format",
            ));
        }
        let tracks = self.destination_tracks(dest);
        if dest.protocol != DestinationProtocol::Srt && tracks.len() > 1 {
            return Err(CoreError::invalid_field(
                field,
                "FLV/RTMP carries exactly one audio track",
            ));
        }
        let channel_count = self.declared_channel_count();
        for track in &tracks {
            if !(32..=512).contains(&track.bitrate_kbps) {
                return Err(CoreError::invalid_field(
                    field,
                    format!("'{}' bitrate must be in 32..=512 kbps", track.name),
                ));
            }
            for contrib in track.left.iter().chain(&track.right) {
                if !(1..=channel_count).contains(&contrib.channel) {
                    return Err(CoreError::InvalidChannelNumber {
                        channel: contrib.channel,
                        max: channel_count,
                    });
                }
                validate_gain_db(&field, contrib.gain_db)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_YAML: &str = include_str!("../../../config/examples/program-example.yaml");
    const BASELINE_8CH_YAML: &str =
        include_str!("../../../config/examples/program-4x-8ch-cbr.yaml");

    #[test]
    fn validates_decklink_embedded_audio_positions() {
        let mut cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML).unwrap();
        cfg.input.input_type = InputType::Decklink;
        cfg.input.audio_map = vec![AudioMapEntry {
            track: 0,
            channel: 15,
            to: 1,
        }];
        assert!(cfg.validate_input().is_err());
        cfg.input.device_number = Some(0);
        assert!(cfg.validate_input().is_ok());
        cfg.input.audio_map[0].channel = 16;
        assert!(cfg.validate_input().is_err());
        cfg.input.audio_map[0].channel = 0;
        cfg.input.audio_map[0].track = 1;
        assert!(cfg.validate_input().is_err());
    }

    #[test]
    fn validates_decklink_card_and_connector() {
        let check = |fields: &str, format: &str| {
            let mut cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML).unwrap();
            let mut input = serde_json::to_value(&cfg.input).unwrap();
            input["type"] = "decklink".into();
            input["video"]["format"] = format.into();
            input["audio_map"] = serde_json::json!([{ "track": 0, "channel": 0, "to": 1 }]);
            let extra: serde_json::Value = serde_json::from_str(fields).unwrap();
            for (name, value) in extra.as_object().unwrap() {
                input[name] = value.clone();
            }
            cfg.input = serde_json::from_value(input).unwrap();
            cfg.validate_input()
                .ok()
                .and_then(|()| cfg.input.decklink_device())
        };
        let cases = [
            (r#"{"device_number": 5}"#, "1080p5994", Some(5)),
            (r#"{"card": "duo_2", "connector": 2}"#, "1080p5994", Some(2)),
            (
                r#"{"card": "quad_2", "connector": 8}"#,
                "1080i5994",
                Some(7),
            ),
            (
                r#"{"card": "8k_pro_g2", "device_number": 6}"#,
                "2160p5994",
                Some(6),
            ),
            (
                r#"{"card": "duo_2", "connector": 1, "apply_card_profile": true}"#,
                "1080p50",
                Some(0),
            ),
            (
                r#"{"device_number": 0, "video": {"format": "1080i5994", "field_order": "bff", "color": "bt709-limited"}}"#,
                "1080i5994",
                None,
            ),
            (r#"{}"#, "1080p5994", None),
            (r#"{"connector": 1}"#, "1080p5994", None),
            (r#"{"card": "duo_2"}"#, "1080p5994", None),
            (r#"{"card": "duo_2", "connector": 5}"#, "1080p5994", None),
            (
                r#"{"card": "duo_2", "connector": 1, "device_number": 0}"#,
                "1080p5994",
                None,
            ),
            (r#"{"card": "duo_2", "connector": 1}"#, "2160p30", None),
            (
                r#"{"device_number": 0, "apply_card_profile": true}"#,
                "1080p5994",
                None,
            ),
            (
                r#"{"card": "sdi_4k", "connector": 1, "apply_card_profile": true}"#,
                "1080p5994",
                None,
            ),
        ];
        for (fields, format, expected) in cases {
            assert_eq!(check(fields, format), expected, "{fields} {format}");
        }
    }

    #[test]
    fn rejects_decklink_fields_on_srt() {
        let mut cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML).unwrap();
        cfg.input.card = Some(DecklinkCard::Duo2);
        assert!(cfg.validate_input().is_err());
    }

    #[test]
    fn rejects_ambiguous_audio_and_invalid_ids() {
        let mut cfg = ProgramConfig::from_yaml_str(BASELINE_8CH_YAML).unwrap();
        cfg.destinations[1].tracks = cfg.destination_tracks(&cfg.destinations[1]);
        assert!(cfg.validate().is_err());
        cfg.destinations[1].tracks.clear();
        cfg.destinations[0].id = "a/b".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validates_freeze_json_and_defaults() {
        let cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML).unwrap();
        assert_eq!(cfg.contingency.freeze, default_freeze());
        let mut json = serde_json::to_value(cfg).unwrap();
        json["contingency"]["freeze"] = serde_json::json!({});
        let parsed = ProgramConfig::from_yaml_str(&json.to_string()).unwrap();
        assert_eq!(
            parsed.contingency.freeze,
            Some(FreezeConfig {
                frame: 1,
                recovery_frames: 5
            })
        );
        for field in ["frame", "recovery_frames"] {
            for value in [0, 1, 10, 11] {
                json["contingency"]["freeze"] = serde_json::json!({(field): value});
                assert_eq!(
                    ProgramConfig::from_yaml_str(&json.to_string()).is_ok(),
                    (1..=10).contains(&value)
                );
            }
        }
    }

    #[test]
    fn parses_repository_program_example_yaml() {
        let cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML)
            .expect("repository program-example.yaml must stay valid");
        assert_eq!(cfg.config_version, 1);
        assert_eq!(cfg.program.id, "pgm1");
        assert_eq!(cfg.destinations.len(), 3);
        assert_eq!(cfg.delays, DelayConfig::default());
        assert!(cfg.video_profiles.contains_key("hd-6m"));
    }

    #[test]
    fn parses_8ch_cbr_baseline_with_delays_and_no_transport_bitrate() {
        let cfg = ProgramConfig::from_yaml_str(BASELINE_8CH_YAML)
            .expect("8ch CBR baseline YAML must parse cleanly");
        assert_eq!(cfg.declared_channel_count(), 8);
        assert_eq!(cfg.delays.video_ms, 0);
        assert_eq!(cfg.delays.audio_ms, 40);
        let profile = cfg.video_profiles.get("hd-cbr-6m").unwrap();
        assert_eq!(profile.rate_control, RateControlMode::Cbr);
        assert_eq!(profile.bitrate_kbps, 6000);
        assert_eq!(profile.vbv_buffer_ms, Some(1000));
        assert_eq!(profile.chroma, ChromaSubsampling::Yuv420);

        let srt = cfg
            .destinations
            .iter()
            .find(|d| d.id == "srt-8ch-cbr")
            .unwrap();
        assert_eq!(srt.transport_bitrate_kbps, None);
        assert_eq!(cfg.destination_audio_bitrate_kbps(srt), 768);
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
    fn rejects_undersized_srt_transport_bitrate() {
        let with_transport_bitrate = |kbps: u32| {
            let yaml = BASELINE_8CH_YAML.replace(
                "audio_format: aac-4x2",
                &format!("transport_bitrate_kbps: {kbps}\n    audio_format: aac-4x2"),
            );
            ProgramConfig::from_yaml_str(&yaml)
        };
        let accepted = with_transport_bitrate(8000).expect("8000 kbps must parse");
        assert_eq!(accepted.destinations[1].transport_bitrate_kbps, Some(8000));
        let err = with_transport_bitrate(6200)
            .expect_err("transport bitrate below video+audio+overhead must fail");
        assert!(matches!(err, CoreError::TransportBitrateTooLow { .. }));
    }

    #[test]
    fn rejects_transport_bitrate_on_rtmp_destination() {
        let yaml = BASELINE_8CH_YAML.replace(
            "video_profile: hd-cbr-6m\n    tracks:",
            "video_profile: hd-cbr-6m\n    transport_bitrate_kbps: 8000\n    tracks:",
        );
        let err = ProgramConfig::from_yaml_str(&yaml)
            .expect_err("transport_bitrate_kbps on RTMP must fail");
        assert!(matches!(err, CoreError::UnsupportedTransportBitrate { .. }));
    }

    #[test]
    fn rejects_excessive_audio_delay_and_zero_video_bitrate() {
        let bad_delay = BASELINE_8CH_YAML.replace("audio_ms: 40", "audio_ms: 25000");
        assert!(matches!(
            ProgramConfig::from_yaml_str(&bad_delay),
            Err(CoreError::InvalidDelayMs {
                stream: "audio",
                ..
            })
        ));

        let zero_bitrate = BASELINE_8CH_YAML.replace("bitrate_kbps: 6000", "bitrate_kbps: 0");
        assert!(matches!(
            ProgramConfig::from_yaml_str(&zero_bitrate),
            Err(CoreError::InvalidBitrate { .. })
        ));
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

    #[test]
    fn rejects_misconfigurations_that_previously_passed_silently() {
        let base = BASELINE_8CH_YAML;
        let cases = [
            (
                "typo in a field",
                "audio_format: aac-4x2",
                "audio_fromat: aac-4x2",
            ),
            ("unparseable fps", "fps: 60000/1001", "fps: fast"),
            (
                "odd resolution",
                "resolution: 1920x1080",
                "resolution: 1921x1080",
            ),
            ("zero GOP", "gop_frames: 120", "gop_frames: 0"),
            (
                "duplicate channel route",
                "channel: 1, to: 2",
                "channel: 1, to: 1",
            ),
            (
                "undeclared channel in mix",
                "channel: 5, gain_db: -3",
                "channel: 9, gain_db: -3",
            ),
            ("absurd gain", "gain_db: -3", "gain_db: 90"),
            (
                "multitrack over RTMP",
                "video_profile: hd-cbr-6m\n    tracks:",
                "video_profile: hd-cbr-6m\n    audio_format: aac-4x2\n    unused:",
            ),
            (
                "listener without port",
                "  port_env: PGM1_SRT_IN_PORT\n",
                "",
            ),
            (
                "audio track beyond any real program map",
                "track: 0, channel: 0, to: 1",
                "track: 65535, channel: 0, to: 1",
            ),
            (
                "bitrate that overflows bits per second",
                "    bitrate_kbps: 6000\n",
                "    bitrate_kbps: 4294968\n",
            ),
            (
                "SRT window beyond what the socket accepts",
                "latency_ms: 300",
                "latency_ms: 4294967295",
            ),
            (
                "instant failover",
                "failover_confirm_ms: 1000",
                "failover_confirm_ms: 0",
            ),
        ];
        for (label, from, to) in cases {
            assert!(base.contains(from), "{label}: pattern missing from example");
            let result = ProgramConfig::from_yaml_str(&base.replacen(from, to, 1));
            assert!(result.is_err(), "{label} must be rejected");
        }
    }

    #[test]
    fn requires_frame_rate_not_field_rate_when_preserving_interlace() {
        let field_rate = EXAMPLE_YAML
            .replace("encoder: nvenc", "encoder: x264")
            .replace("interlaced: deinterlace", "interlaced: preserve");
        assert!(ProgramConfig::from_yaml_str(&field_rate).is_err());
        let frame_rate = field_rate.replace("fps: 60000/1001", "fps: 30000/1001");
        let cfg = ProgramConfig::from_yaml_str(&frame_rate).unwrap();
        assert!(cfg.output_interlaced());
        assert_eq!(cfg.program_frame_rate(), FrameRate::new(30_000, 1001));
    }

    #[test]
    fn rejects_interlaced_output_on_encoders_without_field_encoding() {
        let preserved = EXAMPLE_YAML
            .replace("interlaced: deinterlace", "interlaced: preserve")
            .replace("fps: 60000/1001", "fps: 30000/1001");
        for encoder in ["nvenc", "openh264"] {
            let yaml = preserved.replace("encoder: nvenc", &format!("encoder: {encoder}"));
            let message = ProgramConfig::from_yaml_str(&yaml).unwrap_err().to_string();
            assert!(
                message.contains("cannot encode interlaced"),
                "{encoder}: {message}"
            );
        }
    }

    #[test]
    fn composes_one_frame_per_field_when_deinterlacing() {
        let cfg = ProgramConfig::from_yaml_str(EXAMPLE_YAML).unwrap();
        assert!(!cfg.output_interlaced());
        assert_eq!(cfg.program_frame_rate(), FrameRate::new(60_000, 1001));
    }

    #[test]
    fn resolves_discrete_layout_into_channel_pairs() {
        let cfg = ProgramConfig::from_yaml_str(BASELINE_8CH_YAML).unwrap();
        let tracks = cfg.destination_tracks(&cfg.destinations[1]);
        let pairs: Vec<_> = tracks
            .iter()
            .map(|t| (t.left[0].channel, t.right[0].channel))
            .collect();
        assert_eq!(pairs, [(1, 2), (3, 4), (5, 6), (7, 8)]);
    }
}
