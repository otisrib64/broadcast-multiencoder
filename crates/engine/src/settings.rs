//! Resolves `*_env` references into live endpoints and rejects configurations
//! the engine cannot honor, instead of silently degrading them.
//! Called by `bme-engine validate` and `Engine::start` before opening any device or socket.

use std::time::Duration;

use bme_core::config::{next_backoff_ms, InputType, SrtMode};
use bme_core::{
    redact_secrets, validate_rtmp_uri, validate_srt_uri, with_default_srt_latency,
    ChromaSubsampling, CoreError, DestinationConfig, DestinationProtocol, ProgramConfig,
    RateControlMode, ReconnectPolicy, VideoCodec, VideoEncoder, VideoProfile,
};

/// Quick enough that the peer's next attempt lands.
const LISTENER_RETRY: Duration = Duration::from_millis(200);
/// After repeated failures, such as a port already in use.
const LISTENER_RETRY_SLOW: Duration = Duration::from_secs(1);
const MIN_QUERY_SECRET_LEN: usize = 6;
const SRT_PASSPHRASE_LEN: std::ops::RangeInclusive<usize> = 10..=79;

/// Removes this process's own secrets verbatim, then applies pattern redaction.
#[derive(Clone, Default)]
pub struct Redactor(Vec<String>);

impl Redactor {
    /// Hide known values before logging. A matching secret shorter than six bytes
    /// causes the entire message to be withheld.
    pub fn apply(&self, text: &str) -> String {
        // A one-letter key could destroy the surrounding diagnostic. Fail closed instead.
        if self.0.iter().any(|s| s.len() < 6 && text.contains(s)) {
            return "[REDACTED]".to_owned();
        }
        let without_known = self.0.iter().fold(text.to_string(), |t, secret| {
            t.replace(secret, "[REDACTED]")
        });
        redact_secrets(&without_known)
    }
}

/// Resolved network endpoint. `Debug` is intentionally not implemented.
#[derive(Clone)]
pub struct Endpoint {
    /// Resolved transport address. May contain credentials or a stream key.
    pub uri: String,
    /// Separate SRT secret, if configured through an environment reference.
    pub passphrase: Option<String>,
    /// Filter diagnostics using the secrets associated with this endpoint.
    pub redactor: Redactor,
}

impl Endpoint {
    fn new(uri: String, key: Option<String>, passphrase: Option<String>) -> Self {
        let configured = key.into_iter().chain(passphrase.clone());
        let redactor = Redactor(configured.chain(embedded_secrets(&uri)).collect());
        Self {
            uri,
            passphrase,
            redactor,
        }
    }

    /// Attempts start at one. For callers, 0.5 selects no jitter.
    /// Backing off is a courtesy to a server we dial. A listener has none, and while its port is
    /// closed the peer that could put it back on air is refused.
    pub fn retry_wait(&self, policy: ReconnectPolicy, attempt: u32, jitter_unit: f64) -> Duration {
        match (self.is_srt_listener(), attempt) {
            (true, ..=3) => LISTENER_RETRY,
            (true, _) => LISTENER_RETRY_SLOW,
            (false, _) => Duration::from_millis(next_backoff_ms(policy, attempt, jitter_unit)),
        }
    }

    /// In listener mode there is no peer to dial, so waiting is not a failure.
    pub fn is_srt_listener(&self) -> bool {
        let Some(address) = self.uri.strip_prefix("srt://") else {
            return false;
        };
        // Without `mode`, GStreamer listens when there is no host to call.
        query_value(&self.uri, "mode").map_or(address.starts_with(':'), |mode| mode == "listener")
    }
}

fn query_value<'a>(uri: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = uri.split_once('?')?;
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    pairs
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

/// Secrets an operator wrote into the URL. A server may quote them alone in an error, where no
/// URL pattern can recognize them.
fn embedded_secrets(uri: &str) -> Vec<String> {
    let address = uri.split_once("://").map_or(uri, |(_, rest)| rest);
    let authority = address.split(['/', '?']).next().unwrap_or_default();
    let password = authority
        .rsplit_once('@')
        .and_then(|(user, _)| user.split_once(':'))
        .map(|(_, password)| password);
    let found = if uri.starts_with("srt://") {
        let values = ["passphrase", "streamid"].map(|key| query_value(uri, key));
        values.into_iter().flatten().collect()
    } else {
        let path = address[authority.len()..].trim_start_matches('/');
        let key = Some(path.split_once(['/', '?']).map_or(path, |(_, key)| key));
        let last_segment = key.and_then(|key| key.rsplit('/').next());
        let without_query = last_segment.and_then(|key| key.split('?').next());
        let query_values = key.into_iter().flat_map(|key| {
            let pieces = key.split(['?', '&', '/']);
            let values = pieces.filter_map(|piece| piece.split_once('=').map(|(_, value)| value));
            // Not the 1 of `?ds=1`, whose removal would erase whole messages.
            values.filter(|value| value.len() >= MIN_QUERY_SECRET_LEN)
        });
        let parts = key.into_iter().chain(last_segment).chain(without_query);
        parts.chain(query_values).collect::<Vec<_>>()
    };
    let secrets = found.into_iter().chain(password);
    secrets
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Read a named variable at startup. Required references reject None and empty values.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn require(lookup: EnvLookup, name: &str) -> Result<String, CoreError> {
    lookup(name)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CoreError::invalid_field(name, "environment variable is not set"))
}

fn passphrase(lookup: EnvLookup, name: Option<&String>) -> Result<Option<String>, CoreError> {
    let Some(name) = name else { return Ok(None) };
    let value = require(lookup, name)?;
    if SRT_PASSPHRASE_LEN.contains(&value.len()) {
        return Ok(Some(value));
    }
    Err(CoreError::invalid_field(
        name,
        "SRT passphrase must have 10 to 79 characters",
    ))
}

/// Resolved network endpoint or DeckLink device number for the ingest worker.
pub enum InputSource {
    Srt(Endpoint),
    Decklink(u16),
}

/// Resolve a supported input before starting ingest. Call `ensure_supported`
/// first; non-DeckLink input types are treated as SRT. Does not inject a
/// default latency because `srtsrc` takes `input.latency_ms` directly. Rejects
/// missing settings, malformed SRT addresses and invalid passphrase lengths.
pub fn input_endpoint(cfg: &ProgramConfig, lookup: EnvLookup) -> Result<InputSource, CoreError> {
    if cfg.input.input_type == InputType::Decklink {
        return cfg
            .input
            .device_number
            .map(InputSource::Decklink)
            .ok_or_else(|| {
                CoreError::invalid_field("input.device_number", "required for DeckLink")
            });
    }
    let input = &cfg.input;
    let uri = match input.mode {
        SrtMode::Listener => {
            let name = input.port_env.as_deref().unwrap_or_default();
            let port: u16 = require(lookup, name)?
                .parse()
                .map_err(|_| CoreError::invalid_field(name, "expected a UDP port"))?;
            format!("srt://0.0.0.0:{port}?mode=listener")
        }
        SrtMode::Caller => require(lookup, input.url_env.as_deref().unwrap_or_default())?,
    };
    validate_srt_uri(&uri)?;
    let passphrase = passphrase(lookup, input.passphrase_env.as_ref())?;
    Ok(InputSource::Srt(Endpoint::new(uri, None, passphrase)))
}

/// Resolve one output before spawning its worker. RTMP keys extend the URL,
/// and SRT URLs without a latency parameter receive the 300 ms default.
/// An invalid address or missing referenced variable aborts startup.
pub fn destination_endpoint(
    dest: &DestinationConfig,
    lookup: EnvLookup,
) -> Result<Endpoint, CoreError> {
    let base = require(lookup, &dest.url_env)?;
    let passphrase = passphrase(lookup, dest.passphrase_env.as_ref())?;
    let key = match &dest.key_env {
        Some(name) => Some(require(lookup, name)?),
        None => None,
    };
    let uri = match (&dest.protocol, &key) {
        (DestinationProtocol::Srt, _) => with_default_srt_latency(validate_srt_uri(&base)?),
        (_, Some(key)) => format!("{}/{key}", base.trim_end_matches('/')),
        (_, None) => base,
    };
    if dest.protocol != DestinationProtocol::Srt {
        validate_rtmp_uri(&uri)?;
    }
    Ok(Endpoint::new(uri, key, passphrase))
}

/// The limits of the encoders in general. A card may accept less, which shows when it starts.
fn ensure_encoder_settings(profile: &VideoProfile) -> Result<(), CoreError> {
    let is_nvenc = profile.encoder == VideoEncoder::Nvenc;
    let (max_bframes, max_lookahead) = match profile.encoder {
        VideoEncoder::Nvenc => (7, 32),
        VideoEncoder::X264 => (16, 250),
        VideoEncoder::Openh264 => (0, 0),
    };
    let rate_controls: &[RateControlMode] = if is_nvenc {
        &[RateControlMode::Cbr, RateControlMode::Vbr]
    } else {
        &[RateControlMode::Cbr]
    };
    let has_known_preset = matches!(
        profile.preset.as_str(),
        "p1" | "p2" | "p3" | "p4" | "p5" | "p6" | "p7"
    );
    let has_known_tune = matches!(profile.tune.as_str(), "hq" | "ll" | "ull");
    // CPU encoders ignore the required `preset` and `tune` config fields.
    let checks = [
        (
            "rate_control",
            rate_controls.contains(&profile.rate_control),
            "use cbr, or vbr on nvenc: cqp would ignore bitrate_kbps".to_owned(),
        ),
        (
            "bframes",
            profile.bframes <= max_bframes,
            format!("this encoder takes at most {max_bframes}"),
        ),
        (
            "lookahead",
            profile.lookahead <= max_lookahead,
            format!("this encoder takes at most {max_lookahead}"),
        ),
        (
            "preset",
            !is_nvenc || has_known_preset,
            "expected p1 to p7".to_owned(),
        ),
        (
            "tune",
            !is_nvenc || has_known_tune,
            "expected hq, ll, or ull".to_owned(),
        ),
    ];
    let broken = checks.into_iter().find(|(_, is_valid, _)| !is_valid);
    broken.map_or(Ok(()), |(field, _, reason)| {
        Err(CoreError::invalid_field(
            format!("video_profiles.{field}"),
            reason,
        ))
    })
}

/// Check engine restrictions on a parsed program without opening devices or resolving
/// environment variables. Even validation logs a warning for fixed transport rates.
pub fn ensure_supported(cfg: &ProgramConfig) -> Result<(), CoreError> {
    let unsupported = |field: &str, what: &str| {
        Err(CoreError::invalid_field(
            field,
            format!("{what} is not implemented by this engine version"),
        ))
    };
    if !matches!(cfg.input.input_type, InputType::Srt | InputType::Decklink) {
        return unsupported("input.type", "NDI or ST 2110 ingest");
    }
    if cfg.input.video.color.is_hdr() {
        return unsupported("input.video.color", "HDR");
    }
    for profile in cfg.video_profiles.values() {
        ensure_encoder_settings(profile)?;
        if profile.chroma != ChromaSubsampling::Yuv420 {
            return unsupported("video_profiles.chroma", "4:2:2/4:4:4 encoding");
        }
        if profile.output_color.is_some_and(|c| c.is_hdr()) {
            return unsupported("video_profiles.output_color", "HDR");
        }
        if profile.codec != VideoCodec::H264 && profile.encoder != VideoEncoder::Nvenc {
            return unsupported("video_profiles.codec", "H.265 or AV1 on a CPU encoder");
        }
    }
    for dest in &cfg.destinations {
        // The program clock reference (PCR) tells receivers how far the sender clock
        // has advanced. A fixed transport rate can put it ahead of decoding time on
        // scene changes when null-packet padding outpaces coded pictures.
        if dest.transport_bitrate_kbps.is_some() {
            bme_service::log_event(
                bme_service::Level::Warn,
                "unsafe_fixed_muxrate",
                serde_json::json!({"destination":dest.id,"risk":"PCR may lead decode timestamps"}),
            );
        }
        let codec = cfg.video_profiles.get(&dest.video_profile).map(|p| p.codec);
        // The mapping of AV1 to MPEG-TS is still a draft.
        if dest.protocol == DestinationProtocol::Srt && codec == Some(VideoCodec::Av1) {
            return unsupported("destinations.video_profile", "AV1 over SRT");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = include_str!("../../../config/examples/program-4x-8ch-cbr.yaml");

    fn env(name: &str) -> Option<String> {
        let value = match name {
            "PGM1_SRT_IN_PORT" => "9001",
            "PGM1_SRT_IN_PASSPHRASE" => "input-secret",
            "PGM1_RTMP_A_URL" => "rtmp://ingest.example/live/",
            "PGM1_RTMP_A_KEY" => "k3y-s3cret",
            "PGM1_SRT_OUT_URL" => "srt://receiver.example:9000?mode=caller",
            "PGM1_SRT_OUT_PASSPHRASE" => "correct-horse-battery",
            _ => return None,
        };
        Some(value.to_string())
    }

    #[test]
    fn protects_secrets_quoted_without_the_uri() {
        assert_eq!(Redactor(vec!["x".into()]).apply("exit x"), "[REDACTED]");
        for uri in [
            "srt://example:9000?Passphrase=hidden-key",
            "rtmps://example/hidden-key",
        ] {
            let endpoint = Endpoint::new(uri.into(), None, None);
            assert_eq!(endpoint.redactor.apply("bad hidden-key"), "bad [REDACTED]");
        }
    }

    #[test]
    fn protects_a_key_quoted_without_its_query() {
        for uri in [
            "rtmps://example/rtmp/hidden-key?ds=1",
            "rtmp://example/live?auth=hidden-key&ds=1",
            "rtmp://example/live?auth=hidden-key/other",
        ] {
            let endpoint = Endpoint::new(uri.into(), None, None);
            let quoted = endpoint.redactor.apply("1 stream 'hidden-key' refused");
            assert_eq!(quoted, "1 stream '[REDACTED]' refused", "{uri}");
        }
    }

    #[test]
    fn resolves_endpoints_and_redacts_their_secrets_verbatim() {
        let cfg = ProgramConfig::from_yaml_str(YAML).unwrap();
        ensure_supported(&cfg).unwrap();
        let InputSource::Srt(input) = input_endpoint(&cfg, &env).unwrap() else {
            panic!("expected SRT input");
        };
        assert_eq!(input.uri, "srt://0.0.0.0:9001?mode=listener");
        let rtmp = destination_endpoint(&cfg.destinations[0], &env).unwrap();
        assert_eq!(rtmp.uri, "rtmp://ingest.example/live/k3y-s3cret");
        assert_eq!(
            rtmp.redactor.apply("stream k3y-s3cret denied"),
            "stream [REDACTED] denied"
        );
        let srt = destination_endpoint(&cfg.destinations[1], &env).unwrap();
        assert!(!srt.uri.contains("horse"));
        assert_eq!(
            srt.redactor.apply("bad correct-horse-battery"),
            "bad [REDACTED]"
        );
    }

    #[test]
    fn rejects_incompatible_cpu_encoder_options() {
        let mut cfg = ProgramConfig::from_yaml_str(YAML).unwrap();
        for encoder in [VideoEncoder::X264, VideoEncoder::Openh264] {
            let p = cfg.video_profiles.values_mut().next().unwrap();
            p.encoder = encoder;
            p.bframes = 1;
            p.rate_control = bme_core::RateControlMode::Vbr;
            assert!(ensure_supported(&cfg).is_err());
        }
    }

    #[test]
    fn accepts_only_settings_that_the_encoder_has() {
        let nvenc = VideoEncoder::Nvenc;
        let cases = [
            (nvenc, "p5", "hq", 7, 32, "vbr", true),
            (nvenc, "p1", "ull", 2, 20, "cbr", true),
            (nvenc, "p99", "hq", 0, 0, "cbr", false),
            (nvenc, "p5", "lossless", 0, 0, "cbr", false),
            (nvenc, "p5", "hq", 8, 0, "cbr", false),
            (nvenc, "p5", "hq", 0, 33, "cbr", false),
            (nvenc, "p5", "hq", 0, 0, "cqp", false),
            (VideoEncoder::X264, "any", "any", 16, 250, "cbr", true),
            (VideoEncoder::X264, "p5", "hq", 17, 0, "cbr", false),
            (VideoEncoder::Openh264, "any", "any", 0, 0, "cbr", true),
            (VideoEncoder::Openh264, "p5", "hq", 0, 0, "vbr", false),
            (VideoEncoder::Openh264, "p5", "hq", 0, 1, "cbr", false),
        ];
        let base = ProgramConfig::from_yaml_str(YAML).unwrap();
        for (encoder, preset, tune, bframes, lookahead, rate_control, expected) in cases {
            let mut profile = base.video_profiles.values().next().unwrap().clone();
            profile.encoder = encoder;
            profile.preset = preset.into();
            profile.tune = tune.into();
            profile.bframes = bframes;
            profile.lookahead = lookahead;
            profile.rate_control = serde_json::from_value(rate_control.into()).unwrap();
            assert_eq!(
                ensure_encoder_settings(&profile).is_ok(),
                expected,
                "{encoder:?} {preset} {tune} {bframes} {lookahead} {rate_control}"
            );
        }
    }

    #[test]
    fn accepts_a_codec_only_where_it_can_be_sent() {
        let cases = [
            ("ertmp", "h264", "nvenc", true),
            ("ertmp", "h265", "nvenc", true),
            ("ertmp", "av1", "nvenc", true),
            ("srt", "h265", "nvenc", true),
            ("srt", "av1", "nvenc", false),
            ("ertmp", "av1", "openh264", false),
            ("srt", "h265", "openh264", false),
        ];
        let base = ProgramConfig::from_yaml_str(YAML).unwrap();
        for (protocol, codec, encoder, expected) in cases {
            let mut cfg = base.clone();
            let is_srt = protocol == "srt";
            cfg.destinations
                .retain(|dest| (dest.protocol == DestinationProtocol::Srt) == is_srt);
            for dest in &mut cfg.destinations {
                dest.protocol = serde_json::from_value(protocol.into()).unwrap();
            }
            for profile in cfg.video_profiles.values_mut() {
                profile.codec = serde_json::from_value(codec.into()).unwrap();
                profile.encoder = serde_json::from_value(encoder.into()).unwrap();
            }
            let result = ensure_supported(&cfg);
            assert_eq!(
                result.is_ok(),
                expected,
                "{codec} on {encoder} over {protocol}"
            );
        }
    }

    #[test]
    fn fails_closed_on_missing_or_weak_secrets() {
        let cfg = ProgramConfig::from_yaml_str(YAML).unwrap();
        assert!(destination_endpoint(&cfg.destinations[0], &|_| None).is_err());
        let weak = |name: &str| match name {
            "PGM1_SRT_OUT_PASSPHRASE" => Some("short".to_string()),
            other => env(other),
        };
        assert!(destination_endpoint(&cfg.destinations[1], &weak).is_err());
    }

    #[test]
    fn redacts_secrets_written_inside_the_url() {
        let cases = [
            ("rtmp://ingest.example/live/k3y-s3cret", "k3y-s3cret"),
            ("rtmp://ingest.example/app/inst/k3y-s3cret", "k3y-s3cret"),
            ("rtmp://ingest.example/live?auth=t0ken-1", "auth=t0ken-1"),
            ("rtmp://operator:pa55word@ingest.example/live/x", "pa55word"),
            (
                "srt://h:9000?mode=caller&streamid=publish:cam1",
                "publish:cam1",
            ),
            (
                "srt://h:9000?passphrase=correct-horse&mode=caller",
                "correct-horse",
            ),
        ];
        for (uri, secret) in cases {
            let redactor = Endpoint::new(uri.to_string(), None, None).redactor;
            let shown = redactor.apply(&format!("server refused '{secret}'"));
            assert_eq!(shown, "server refused '[REDACTED]'", "{uri}");
        }
    }

    #[test]
    fn recognizes_every_way_to_write_a_listener() {
        let cases = [
            ("srt://0.0.0.0:9000?mode=listener", true),
            ("srt://:9000", true),
            ("srt://:9000?latency=120", true),
            ("srt://host:9000", false),
            ("srt://host:9000?mode=caller&streamid=mode=listener", false),
            ("rtmp://host/live/mode=listener", false),
        ];
        for (uri, expected) in cases {
            let endpoint = Endpoint::new(uri.to_string(), None, None);
            assert_eq!(endpoint.is_srt_listener(), expected, "{uri}");
        }
    }

    #[test]
    fn retries_a_listener_at_once_and_backs_off_a_caller() {
        let policy = ReconnectPolicy::default();
        let wait = |uri: &str, attempt| {
            let endpoint = Endpoint::new(uri.to_string(), None, None);
            endpoint.retry_wait(policy, attempt, 0.5).as_millis()
        };
        assert_eq!(
            [1, 3, 4, 50].map(|n| wait("srt://:9000", n)),
            [200, 200, 1000, 1000]
        );
        assert_eq!(
            [1, 3, 50].map(|n| wait("srt://h:9000", n)),
            [1000, 4000, 30_000]
        );
    }
}
