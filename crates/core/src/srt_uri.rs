use crate::error::CoreError;

/// Allowlisted SRT query parameter keys safe to mention in error messages.
/// Prevents leaking secrets when an operator mistypes a passphrase without `=`.
const KNOWN_SRT_QUERY_KEYS: &[&str] = &[
    "conntimeo",
    "drifttracer",
    "enforced_encryption",
    "fc",
    "iptos",
    "ipttl",
    "kmpreannounce",
    "kmrefreshrate",
    "latency",
    "linger",
    "localaddress",
    "localport",
    "lossmaxttl",
    "maxbw",
    "messageapi",
    "minversion",
    "mode",
    "mss",
    "nakreport",
    "oheadbw",
    "packetfilter",
    "passphrase",
    "payloadsize",
    "pbkeylen",
    "peeridletimeo",
    "peerlatency",
    "poll-timeout",
    "rcvbuf",
    "rcvlatency",
    "rcvsyn",
    "retransmitalgo",
    "sndbuf",
    "snddropdelay",
    "sndsyn",
    "streamid",
    "tlpktdrop",
    "transtype",
    "tsbpdmode",
];

fn has_forbidden_pipeline_chars(uri: &str) -> bool {
    uri.chars()
        .any(|c| matches!(c, '"' | '\'' | '\n' | '\r' | ' '))
}

/// Validates an SRT URI against `gst-plugins-bad` segfaults (query key without `=`),
/// `#` fragment stripping bypasses, and pipeline injection characters.
pub fn validate_srt_uri(uri: &str) -> Result<&str, CoreError> {
    if !uri.starts_with("srt://") {
        return Err(CoreError::InvalidSrtUri(
            "must start with srt://".to_string(),
        ));
    }
    if has_forbidden_pipeline_chars(uri) {
        return Err(CoreError::InvalidSrtUri(
            "contains characters invalid for pipeline descriptions".to_string(),
        ));
    }
    if uri.contains('#') {
        return Err(CoreError::InvalidSrtUri(
            "must not contain '#' fragment".to_string(),
        ));
    }

    let Some((_, query)) = uri.split_once('?') else {
        return Ok(uri);
    };

    for param in query.split('&').filter(|p| !p.is_empty()) {
        if !param.contains('=') {
            let lower = param.to_ascii_lowercase();
            let label = if KNOWN_SRT_QUERY_KEYS.contains(&lower.as_str()) {
                lower
            } else {
                "unknown key (redacted)".to_string()
            };
            return Err(CoreError::InvalidSrtUri(format!(
                "parameter '{label}' is missing '='"
            )));
        }
    }

    Ok(uri)
}

/// Validates an RTMP/RTMPS URI against scheme and pipeline injection characters.
pub fn validate_rtmp_uri(uri: &str) -> Result<&str, CoreError> {
    if !(uri.starts_with("rtmp://") || uri.starts_with("rtmps://")) {
        return Err(CoreError::InvalidRtmpUri(
            "must start with rtmp:// or rtmps://".to_string(),
        ));
    }
    if has_forbidden_pipeline_chars(uri) {
        return Err(CoreError::InvalidRtmpUri(
            "contains characters invalid for pipeline descriptions".to_string(),
        ));
    }
    Ok(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_srt_uris() {
        let valid = [
            "srt://127.0.0.1:9000",
            "srt://127.0.0.1:9000?mode=caller&latency=200",
            "srt://ingest.example.com:8890?mode=caller&streamid=publish:pgm1&passphrase=secret123456&pbkeylen=16",
        ];
        for uri in valid {
            assert_eq!(validate_srt_uri(uri), Ok(uri));
        }
    }

    #[test]
    fn rejects_invalid_srt_uris_without_leaking_secrets() {
        let cases = [
            ("http://127.0.0.1:9000", "srt://", None),
            ("srt://127.0.0.1:9000?latency", "latency", None),
            (
                "srt://127.0.0.1:9000?my_super_secret_pass",
                "unknown key (redacted)",
                Some("my_super_secret_pass"),
            ),
            (
                "srt://127.0.0.1:9000?mode=caller&streamid=pub#frag",
                "fragment",
                None,
            ),
            (
                "srt://127.0.0.1:9000?mode=caller\" ! fakesink",
                "characters invalid",
                None,
            ),
        ];

        for (uri, expected_fragment, forbidden_secret) in cases {
            let err = validate_srt_uri(uri).expect_err("expected URI rejection");
            let msg = err.to_string();
            assert!(msg.contains(expected_fragment), "got: {msg}");
            if let Some(secret) = forbidden_secret {
                assert!(!msg.contains(secret), "secret leaked in error: {msg}");
            }
        }
    }

    #[test]
    fn validates_rtmp_uris() {
        assert!(validate_rtmp_uri("rtmp://127.0.0.1:1935/live/dest_a").is_ok());
        assert!(validate_rtmp_uri("rtmps://live.example.com/app/key").is_ok());
        assert!(validate_rtmp_uri("http://127.0.0.1/live/k").is_err());
        assert!(validate_rtmp_uri("rtmp://127.0.0.1/live/k ! fakesink").is_err());
    }
}
