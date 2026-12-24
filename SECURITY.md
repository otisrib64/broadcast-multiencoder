# Security

**Please do not open a public issue for a vulnerability.** Use *Report a vulnerability* in the [Security tab](https://github.com/otisrib64/broadcast-multiencoder/security/advisories/new): only the maintainers see it. Say which version or commit you used and how to reproduce the problem. Never send real stream keys.

Fixes go to `main` and to the next release. There are no older supported versions yet.

What we treat as a vulnerability: a secret in a log, an API answer, or an image; a command accepted without the token; anything a network peer can send to stop a program.

What is already in place is in [Architecture](docs/architecture.md#security).
