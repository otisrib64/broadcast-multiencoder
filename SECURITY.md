# Security

**Please do not open a public issue for a vulnerability.** Use *Report a vulnerability* in the [Security tab](https://github.com/otisrib64/broadcast-multiencoder/security/advisories/new): only the maintainers see it. Say which version or commit you used and how to reproduce the problem. Never send real stream keys.

Fixes go to `main` and to the next release. There are no older supported versions yet.

What we treat as a vulnerability: a secret in a log, an API answer, or an image; a command accepted without the token (when a token is required, or from a web page on loopback); anything a network peer can send to stop a program.

Note: secret redaction strips configured secret values verbatim in `bme-engine` and applies best-effort URL pattern matching in `bme-core` ([`redaction.rs`](crates/core/src/redaction.rs)); unrecognized patterns can pass through. Bearer tokens (`BME_API_TOKEN`) are not matched by URL redaction.

What is already in place is in [Architecture](docs/architecture.md#security).
