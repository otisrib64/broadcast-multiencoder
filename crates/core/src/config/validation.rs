//! Check the parsed program before resolving endpoints or starting media.
//! Checks run in order. The caller receives the first configuration error.
//! A transport stream combines video, audio, timing and program tables.
//! Resolution evenness is checked when parsing; encoder, HDR and chroma limits live in `bme-engine`.

use std::collections::HashSet;

use super::{
    DestinationConfig, DestinationProtocol, InputType, InterlacePolicy, ProgramConfig, SrtMode,
    VideoCodec, VideoEncoder, VideoProfile, FREEZE_HISTORY,
};
use crate::audio_mapping::TrackMapping;
use crate::contracts::{validate_gain_db, MAX_DISCRETE_CHANNELS};
use crate::delay::validate_delays;
use crate::error::CoreError;

const SUPPORTED_CONFIG_VERSION: u32 = 1;
const MIN_VBV_BUFFER_MS: u32 = 100;
const MAX_VBV_BUFFER_MS: u32 = 10_000;
const MIN_CONFIRM_MS: u64 = 100;
const MAX_CONFIRM_MS: u64 = 60_000;
const MAX_GOP_FRAMES: u32 = 600;
const MAX_INPUT_LATENCY_MS: u32 = 10_000;
/// The minimum leaves room for decoding (up to 66 ms measured at 1080i).
/// The maximum stays below the program’s raw video queue limit.
const INPUT_RESERVE_MS: std::ops::RangeInclusive<u32> = 100..=1_000;
const MAX_VIDEO_BITRATE_KBPS: u32 = 1_000_000;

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
    // Allow 5% for packet headers, program tables, clock references and padding.
    let required = (elementary.saturating_mul(105)).div_ceil(100);
    u32::try_from(required).unwrap_or(u32::MAX)
}

impl ProgramConfig {
    /// Check the whole program, including unreferenced profiles, before resolving variables.
    pub(super) fn validate(&self) -> Result<(), CoreError> {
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
        // BT.2100 defines HDR as progressive only.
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

    /// Check the device, variable names, timing budget and routes without opening the input.
    pub(super) fn validate_input(&self) -> Result<(), CoreError> {
        let input = &self.input;
        self.validate_input_device()?;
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
        // Each input is expanded onto the shared bus before addition. Duplicate targets
        // would let two sources feed the same program channel.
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

    fn validate_input_device(&self) -> Result<(), CoreError> {
        let input = &self.input;
        if input.input_type == InputType::Decklink {
            if input.device_number.is_none() {
                return Err(CoreError::invalid_field(
                    "input.device_number",
                    "required for DeckLink",
                ));
            }
            if input
                .audio_map
                .iter()
                .any(|entry| entry.track != 0 || entry.channel >= 16)
            {
                return Err(CoreError::invalid_field(
                    "input.audio_map",
                    "DeckLink uses track 0 and channels 0..=15",
                ));
            }
        } else if input.device_number.is_some() {
            return Err(CoreError::invalid_field(
                "input.device_number",
                "requires DeckLink",
            ));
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
        // Deinterlacing runs once on the shared input canvas before encoders branch.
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
            // Classic FLV/RTMP has no HDR signaling.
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
            // A channel named twice adds up, and the API refuses the sum it would then show.
            let summed = TrackMapping::from(track);
            for contrib in summed.left.iter().chain(&summed.right) {
                validate_gain_db(&field, contrib.gain_db)?;
            }
        }
        Ok(())
    }
}
