//! Parse one program before starting input, encoders and destinations.
//! Start at `ProgramConfig::from_yaml_str` for parsing and validation.
//! Fields ending in `_env` name environment variables read at engine startup.
//! Names start with an uppercase ASCII letter or underscore and contain only
//! uppercase ASCII letters, digits, or underscores.
//! The schema also covers settings reserved for future use. The engine checks
//! which inputs and encoder settings it can run in `bme-engine`'s `ensure_supported`.

mod validation;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::delay::{DelayConfig, OutputBufferConfig};
use crate::error::CoreError;
use crate::media::{FrameRate, Resolution, VideoFormat};

const DEFAULT_STEREO_AUDIO_KBPS: u32 = 192;
const BACKOFF_JITTER: f64 = 0.2;

/// One input, its shared audio channels and the outputs that use them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramConfig {
    /// Schema version. Only version 1 is accepted.
    pub config_version: u32,
    pub program: ProgramMeta,
    pub input: InputConfig,
    /// Optional labels by program channel number, 1 to 64. A label can extend the
    /// audio bus, the shared set of channels available to every destination.
    #[serde(default)]
    pub channels: BTreeMap<u16, String>,
    /// Independent holds on encoded sound and picture, each 0 to 10,000 ms.
    #[serde(default)]
    pub delays: DelayConfig,
    /// Optional fixed pacing of encoded media. Disabled by default.
    #[serde(default)]
    pub output_buffer: OutputBufferConfig,
    pub contingency: ContingencyConfig,
    /// Defaults to resuming eligible destinations at startup.
    #[serde(default)]
    pub on_restart: RestartPolicy,
    /// Recipes keyed by name. Destinations using the same key share one video encoder.
    pub video_profiles: BTreeMap<String, VideoProfile>,
    /// At least one output. Each ID must be unique within the program.
    pub destinations: Vec<DestinationConfig>,
}

/// Identity used by control and by the engine’s restart files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramMeta {
    /// Nonempty ASCII letters, digits, hyphens or underscores.
    pub id: String,
    pub name: String,
}

/// The engine accepts only SRT and DeckLink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Srt,
    Decklink,
    /// Reserved; refused by `bme-engine`'s `ensure_supported`.
    Ndi,
    /// Reserved; refused by `bme-engine`'s `ensure_supported`.
    St2110,
}

/// Capture device or SRT connection and the expected layout of decoded media.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputConfig {
    #[serde(rename = "type")]
    pub input_type: InputType,
    /// DeckLink device index, required for card input and forbidden otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_number: Option<u16>,
    /// SRT connection role. Defaults to listener.
    #[serde(default)]
    pub mode: SrtMode,
    /// Variable holding the UDP port, required for an SRT listener.
    #[serde(default)]
    pub port_env: Option<String>,
    /// Variable holding the remote `srt://` URL, required for an SRT caller.
    #[serde(default)]
    pub url_env: Option<String>,
    /// Optional variable holding an SRT passphrase of 10 to 79 bytes.
    #[serde(default)]
    pub passphrase_env: Option<String>,
    /// SRT receive window (UDP retransmission buffer) in milliseconds, 0 to 10,000.
    /// Defaults to 300. Separate from the mixer's `reserve_ms`.
    #[serde(default = "default_latency_ms")]
    pub latency_ms: u32,
    /// Mixer timing allowance in milliseconds, 100 to 1,000. Defaults to 150.
    /// Counts later arrivals (still accepted if a frame slot is free) and adds
    /// to output pacing when the output buffer is enabled.
    #[serde(default = "default_reserve_ms")]
    pub reserve_ms: u32,
    pub video: InputVideoConfig,
    /// Only mapped input tracks feed the mixer. Each program channel has at most one source.
    #[serde(default)]
    pub audio_map: Vec<AudioMapEntry>,
}

/// A listener accepts incoming senders. A caller connects to a remote sender.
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

/// The engine accepts only limited-range BT.709 (standard HD color space).
/// Limited (TV) range maps 8-bit luma to 16–235 instead of full-range 0–255.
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
    /// True for either high dynamic range transfer function.
    pub fn is_hdr(self) -> bool {
        matches!(self, Self::HdrHlg | Self::HdrPq)
    }

    /// Canonical configuration spelling, including when parsed from an alias.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bt709Limited => "bt709-limited",
            Self::HdrHlg => "bt2100-hlg",
            Self::HdrPq => "bt2100-pq",
        }
    }
}

/// Picture size, frame rate, scan and color expected at the input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputVideoConfig {
    pub format: VideoFormat,
    /// Order of the two fields when keeping interlaced video.
    #[serde(default)]
    pub field_order: FieldOrder,
    pub color: ColorSpace,
}

/// An interlaced frame has two fields of alternating lines. Tff displays the top
/// field first (default) and Bff the bottom field first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldOrder {
    #[default]
    Tff,
    Bff,
}

impl InputVideoConfig {
    /// Whether the declared format carries two fields per frame.
    pub fn is_interlaced(&self) -> bool {
        self.format.interlaced
    }
}

/// Route one input channel to a program channel. Source indices start at zero
/// and program channel numbers start at one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioMapEntry {
    /// Zero-based position (0 to 63) by ascending audio packet identifier (PID) for SRT.
    /// Each PID identifies one stream in the incoming transport.
    /// DeckLink carries all embedded channels on track zero.
    pub track: u16,
    /// Zero-based channel inside the track, 0 to 63 for SRT or 0 to 15 for DeckLink.
    pub channel: u16,
    /// One-based discrete program channel.
    pub to: u16,
}

/// Automatic recovery waits for stable pictures. Manual recovery needs an
/// operator request to go live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryMode {
    Automatic,
    Manual,
}

/// Startup policy for destinations. Both choices respect restored operator stops.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartPolicy {
    #[default]
    Resume,
    /// Waits for the operator, after a failure as after any other start.
    StayOffAir,
}

/// Decide what viewers see and hear when live pictures stop or return.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContingencyConfig {
    /// Omission enables the default freeze. Explicit null selects the slate on loss.
    #[serde(default = "default_freeze")]
    pub freeze: Option<FreezeConfig>,
    /// Path to the standby picture (slate). The engine uses black without a PNG.
    #[serde(default)]
    pub slate: Option<String>,
    /// Gap before leaving live video, 100 to 60,000 ms.
    pub failover_confirm_ms: u64,
    /// Continuous input needed at startup and for automatic return from the slate,
    /// 100 to 60,000 ms. Return from freeze uses `freeze.recovery_frames`.
    pub recovery_confirm_ms: u64,
    pub recovery: RecoveryMode,
    /// Treatment of incoming sound during freeze or slate. Defaults to Preserve.
    #[serde(default)]
    pub audio: ContingencyAudio,
}

fn default_freeze() -> Option<FreezeConfig> {
    Some(FreezeConfig::default())
}

/// Upper bound for both the retained frame position and the recovery count.
pub const FREEZE_HISTORY: usize = 10;

/// Hold a recent input picture until enough new frames arrive or the operator intervenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FreezeConfig {
    /// Count back from the newest frame, 1 to 10. Defaults to 1. With less history
    /// the oldest available picture is used.
    pub frame: usize,
    /// Consecutive input pictures needed for automatic return from freeze, 1 to 10.
    /// Defaults to 5. Repeats generated by the mixer do not count.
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

/// Preserve keeps the live sound path open. Silence mutes it outside live video.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContingencyAudio {
    #[default]
    Preserve,
    Silence,
}

/// Compressed video format sent to every destination using this profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
}

/// Implementation that turns raw pictures into the selected codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    Nvenc,
    /// GPL; present only in the QA image.
    X264,
    /// BSD CPU encoder: progressive, constrained baseline. Zero-GPL fallback without a GPU.
    Openh264,
}

/// Preserve keeps both fields at the input size and frame rate. Deinterlace
/// composes one progressive picture per field before output rate conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterlacePolicy {
    Preserve,
    Deinterlace,
}

/// CBR targets a constant bitrate. VBR allows a variable rate on NVENC.
/// The engine rejects constant quantizer mode (CQP) because it ignores the bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateControlMode {
    Cbr,
    Vbr,
    Cqp,
}

/// Chroma sampling sets the resolution of color relative to brightness.
/// The engine encodes only 4:2:0, with half the color resolution on each axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromaSubsampling {
    #[default]
    Yuv420,
    Yuv422,
    Yuv444,
}

/// One video encoding recipe. The engine validates all recipes and builds only
/// those selected by a destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoProfile {
    pub codec: VideoCodec,
    pub encoder: VideoEncoder,
    pub resolution: Resolution,
    /// Output *frame* rate: `1080i59.94` is `30000/1001` because interlaced
    /// broadcast names state field rate and two fields make one frame.
    pub fps: FrameRate,
    pub interlaced: InterlacePolicy,
    #[serde(default)]
    pub chroma: ChromaSubsampling,
    pub rate_control: RateControlMode,
    /// Target video rate in kilobits per second, 1 to 1,000,000, excluding audio.
    pub bitrate_kbps: u32,
    /// Decoder buffer model (VBV) expressed as 100 to 10,000 ms of video.
    /// NVENC and x264 use 1,000 ms if omitted.
    #[serde(default)]
    pub vbv_buffer_ms: Option<u32>,
    /// Group of pictures (GOP) length in frames, 1 to 600. A requested keyframe
    /// can start a new group early.
    pub gop_frames: u32,
    /// NVENC speed and quality setting, `p1` (fastest) through `p7` (highest quality).
    /// Required even for CPU encoders, which ignore it.
    pub preset: String,
    /// NVENC tuning for quality (hq), low latency (ll) or ultra-low latency (ull).
    /// Required even for CPU encoders, which ignore it.
    pub tune: String,
    /// Pictures that can depend on later pictures in display order. Defaults to zero.
    /// Maximum 7 for NVENC, 16 for x264 and zero for OpenH264.
    #[serde(default)]
    pub bframes: u8,
    /// Future frames the encoder inspects to improve rate control at the cost of delay.
    /// Zero by default; maximum 32 for NVENC, 250 for x264 and zero for OpenH264.
    #[serde(default)]
    pub lookahead: u8,
    /// None inherits the input color for destination checks.
    #[serde(default)]
    pub output_color: Option<ColorSpace>,
}

/// Classic RTMP uses H.264. Enhanced RTMP also carries H.265 or AV1.
/// SRT outputs use a transport stream with H.264 or H.265.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationProtocol {
    Rtmp,
    Ertmp,
    Srt,
}

impl DestinationProtocol {
    /// Lowercase protocol name used in configuration and errors.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtmp => "rtmp",
            Self::Ertmp => "ertmp",
            Self::Srt => "srt",
        }
    }
}

/// One independently controlled connection with a video profile and stereo mixes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationConfig {
    /// Stable destination ID for commands and saved state. Same character rules as the program ID.
    pub id: String,
    pub protocol: DestinationProtocol,
    /// Variable holding the destination URL, including any transport options.
    pub url_env: String,
    /// Optional variable holding the stream key appended to an RTMP URL.
    #[serde(default)]
    pub key_env: Option<String>,
    /// Optional variable holding an SRT passphrase of 10 to 79 bytes.
    #[serde(default)]
    pub passphrase_env: Option<String>,
    /// Name of an entry in the program’s video profiles.
    pub video_profile: String,
    /// Shorthand for consecutive stereo pairs. Mutually exclusive with nonempty tracks.
    #[serde(default)]
    pub audio_format: Option<AudioLayout>,
    /// Optional fixed SRT transport rate in kbps. Must cover video plus audio
    /// and at least 5% overhead. None selects variable transport rate. Fixed
    /// muxrate can push the stream clock (PCR, Program Clock Reference) ahead of
    /// decoding time (`bme-engine` warns on startup).
    #[serde(default)]
    pub transport_bitrate_kbps: Option<u32>,
    /// Explicit stereo mixes in delivery order. RTMP and Enhanced RTMP permit one track.
    #[serde(default)]
    pub tracks: Vec<AudioTrackMix>,
    /// None uses a 1,000 ms initial retry and a 30,000 ms base cap for callers.
    #[serde(default)]
    pub reconnect: Option<ReconnectPolicy>,
}

/// Pack consecutive program channels into stereo AAC pairs (AAC is a lossy audio
/// codec, encoded here as stereo at 48 kHz). Pair one carries channels 1 and 2 at
/// unity gain. The layouts produce four or eight pairs.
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

/// Compression used for a destination audio track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Aac,
}

/// One stereo output. Contributions on each side add together. An empty side is silent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioTrackMix {
    pub name: String,
    pub codec: AudioCodec,
    /// Combined rate for the stereo pair, 32 to 512 kbps.
    pub bitrate_kbps: u32,
    #[serde(rename = "L", default)]
    pub left: Vec<ChannelContribution>,
    #[serde(rename = "R", default)]
    pub right: Vec<ChannelContribution>,
}

/// One source in the sum for the left or right output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelContribution {
    /// One-based program channel up to the declared channel count.
    pub channel: u16,
    /// Finite gain in decibels with no lower bound. Zero preserves amplitude. Each
    /// gain and the combined gain for repeated channels must be at most +24 dB.
    pub gain_db: f64,
}

/// Exponential retry settings for outgoing connections. SRT listeners use separate waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconnectPolicy {
    /// Positive first retry base in milliseconds, at most the maximum base.
    pub initial_backoff_ms: u64,
    /// Upper bound before jitter. The final wait can exceed it.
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

/// Return the retry wait in milliseconds. Attempts zero and one use the initial
/// base. Double at most 20 times and cap the base before adding ±20% jitter.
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
    /// Parse and validate a program, trying JSON first and then YAML. If neither
    /// parses, report the YAML error. Environment values are resolved later.
    pub fn from_yaml_str(raw: &str) -> Result<Self, CoreError> {
        // JSON object keys are strings, including numeric channel IDs.
        let cfg: Self = serde_json::from_str(raw)
            .or_else(|_| serde_yaml_ng::from_str(raw))
            .map_err(|e| CoreError::YamlParse(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read a UTF-8 file synchronously and validate its contents. Read errors
    /// include the file path. Parse and configuration errors propagate.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path_ref = path.as_ref();
        let raw = fs::read_to_string(path_ref).map_err(|e| CoreError::Io {
            path: path_ref.display().to_string(),
            message: e.to_string(),
        })?;
        Self::from_yaml_str(&raw)
    }

    /// Highest declared discrete audio channel index (minimum 2; validation caps indices at 64).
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

    /// Use explicit tracks first, then the requested channel pairs. With neither,
    /// send channels 1 and 2. Generated pairs use 192 kbps each.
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

    /// Whether interlaced fields survive to the encoders. Returns `false` if any
    /// profile disagrees; validation enforces agreement on interlaced input.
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
                "repeated channel whose sum is too loud",
                "channel: 5, gain_db: -3",
                "channel: 1, gain_db: 20 }, { channel: 1, gain_db: 20",
            ),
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
