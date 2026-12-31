//! Filter recognizable secrets in diagnostic text from either service.
//! The engine can also hide configured values with `settings::Redactor`.
//! Keep bearer tokens out of this text. These patterns do not cover them.

use std::sync::OnceLock;

use regex::Regex;

fn userinfo_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Greedy match handles literal '@' characters inside passwords.
    RE.get_or_init(|| Regex::new(r"(://)([^/\s\x22']+)@").expect("valid userinfo regex"))
}

fn srt_secret_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Matches bare and prefixed names (e.g. `srt_passphrase=`) and quoted values with spaces.
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(passphrase|streamid)=("[^"]*"|'[^']*'|[^&\s"']+)"#)
            .expect("valid srt secret regex")
    })
}

fn rtmp_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Redacts after the RTMP app name or query marker, or single-segment `rtmp://host/secret`.
    RE.get_or_init(|| {
        Regex::new(r"(?i)(rtmps?://[^/\s\x22']+/(?:[^/?\s\x22']+[/?])?)([^\s\x22']+)")
            .expect("valid rtmp key regex")
    })
}

/// Hide URL credentials, SRT passphrases and stream IDs, and RTMP or RTMPS keys.
/// Unrecognized text passes through unchanged.
pub fn redact_secrets(input: &str) -> String {
    let step1 = userinfo_regex().replace_all(input, "${1}[REDACTED]@");
    let step2 = srt_secret_regex().replace_all(&step1, "${1}=[REDACTED]");
    rtmp_key_regex()
        .replace_all(&step2, "${1}[REDACTED]")
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_rtmp_srt_and_userinfo_secrets() {
        let cases = [
            ("rtmp://host/secret", "rtmp://host/[REDACTED]", "secret"),
            (
                "failed at rtmp://a.rtmp.youtube.com/live2/xxxx-yyyy-zzzz",
                "failed at rtmp://a.rtmp.youtube.com/live2/[REDACTED]",
                "xxxx-yyyy-zzzz",
            ),
            (
                "failed at rtmps://live-api-s.facebook.com:443/rtmp/FB-12345-secret?ds=1",
                "failed at rtmps://live-api-s.facebook.com:443/rtmp/[REDACTED]",
                "FB-12345-secret",
            ),
            (
                "error srt://host:9000?mode=caller&passphrase=SuperSecret99&streamid=pub:chan1",
                "error srt://host:9000?mode=caller&passphrase=[REDACTED]&streamid=[REDACTED]",
                "SuperSecret99",
            ),
            (
                "auth rtmp://operator:pass123@ingest.local/live/key99",
                "auth rtmp://[REDACTED]@ingest.local/live/[REDACTED]",
                "pass123",
            ),
            (
                "failed at rtmp://cdn.example/live?auth=t0ken-1",
                "failed at rtmp://cdn.example/live?[REDACTED]",
                "t0ken-1",
            ),
            (
                "bad option srt_passphrase=\"correct horse battery\" given",
                "bad option srt_passphrase=[REDACTED] given",
                "horse",
            ),
            (
                "auth rtmp://operator:p@ss123@ingest.local/live/key99",
                "auth rtmp://[REDACTED]@ingest.local/live/[REDACTED]",
                "ss123",
            ),
        ];

        for (raw, expected, secret) in cases {
            let redacted = redact_secrets(raw);
            assert_eq!(redacted, expected);
            assert!(!redacted.contains(secret));
        }
    }
}
