//! Resolves `*_env` references into live endpoints and rejects configurations
//! the engine cannot honor, instead of silently degrading them.

use bme_core::config::{InputType, SrtMode};
use bme_core::{
    redact_secrets, validate_rtmp_uri, validate_srt_uri, ChromaSubsampling, CoreError,
    DestinationConfig, DestinationProtocol, ProgramConfig, VideoCodec, VideoEncoder,
};

const SRT_PASSPHRASE_LEN: std::ops::RangeInclusive<usize> = 10..=79;

/// Removes this process's own secrets verbatim, then applies pattern redaction.
#[derive(Clone, Default)]
pub struct Redactor(Vec<String>);

impl Redactor {
    pub fn apply(&self, text: &str) -> String {
        let without_known = self.0.iter().fold(text.to_string(), |t, secret| {
            t.replace(secret, "[REDACTED]")
        });
        redact_secrets(&without_known)
    }
}

/// Resolved network endpoint. `Debug` is intentionally not implemented.
#[derive(Clone)]
pub struct Endpoint {
    pub uri: String,
    pub passphrase: Option<String>,
    pub redactor: Redactor,
}

impl Endpoint {
    /// In listener mode there is no peer to dial, so waiting is not a failure.
    pub fn is_srt_listener(&self) -> bool {
        self.uri.starts_with("srt://") && self.uri.contains("mode=listener")
    }
}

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

pub fn input_endpoint(cfg: &ProgramConfig, lookup: EnvLookup) -> Result<Endpoint, CoreError> {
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
    let redactor = Redactor(passphrase.iter().cloned().collect());
    Ok(Endpoint {
        uri,
        passphrase,
        redactor,
    })
}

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
        (DestinationProtocol::Srt, _) => validate_srt_uri(&base)?.to_string(),
        (_, Some(key)) => format!("{}/{key}", base.trim_end_matches('/')),
        (_, None) => base,
    };
    if dest.protocol != DestinationProtocol::Srt {
        validate_rtmp_uri(&uri)?;
    }
    let redactor = Redactor(key.into_iter().chain(passphrase.clone()).collect());
    Ok(Endpoint {
        uri,
        passphrase,
        redactor,
    })
}

/// Fails closed on valid configuration that this engine version does not implement.
pub fn ensure_supported(cfg: &ProgramConfig) -> Result<(), CoreError> {
    let unsupported = |field: &str, what: &str| {
        Err(CoreError::invalid_field(
            field,
            format!("{what} is not implemented by this engine version"),
        ))
    };
    if cfg.input.input_type != InputType::Srt {
        return unsupported("input.type", "non-SRT ingest");
    }
    if cfg.input.video.color.is_hdr() {
        return unsupported("input.video.color", "HDR");
    }
    for profile in cfg.video_profiles.values() {
        if profile.chroma != ChromaSubsampling::Yuv420 {
            return unsupported("video_profiles.chroma", "4:2:2/4:4:4 encoding");
        }
        if profile.output_color.is_some_and(|c| c.is_hdr()) {
            return unsupported("video_profiles.output_color", "HDR");
        }
        if profile.codec == VideoCodec::H265 && profile.encoder != VideoEncoder::Nvenc {
            return unsupported("video_profiles.codec", "H.265 on a CPU encoder");
        }
    }
    if cfg
        .destinations
        .iter()
        .any(|d| d.protocol == DestinationProtocol::Ertmp)
    {
        return unsupported("destinations.protocol", "Enhanced RTMP");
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
            "PGM1_RTMP_A_URL" => "rtmp://ingest.example/live/",
            "PGM1_RTMP_A_KEY" => "k3y-s3cret",
            "PGM1_SRT_OUT_URL" => "srt://receiver.example:9000?mode=caller",
            "PGM1_SRT_OUT_PASSPHRASE" => "correct-horse-battery",
            _ => return None,
        };
        Some(value.to_string())
    }

    #[test]
    fn resolves_endpoints_and_redacts_their_secrets_verbatim() {
        let cfg = ProgramConfig::from_yaml_str(YAML).unwrap();
        ensure_supported(&cfg).unwrap();
        assert_eq!(
            input_endpoint(&cfg, &env).unwrap().uri,
            "srt://0.0.0.0:9001?mode=listener"
        );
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
    fn fails_closed_on_missing_or_weak_secrets() {
        let cfg = ProgramConfig::from_yaml_str(YAML).unwrap();
        assert!(destination_endpoint(&cfg.destinations[0], &|_| None).is_err());
        let weak = |name: &str| match name {
            "PGM1_SRT_OUT_PASSPHRASE" => Some("short".to_string()),
            other => env(other),
        };
        assert!(destination_endpoint(&cfg.destinations[1], &weak).is_err());
    }
}
