# ADR 0003 — Community-first licensing

- **Status:** Proposed for maintainer review and CI.
- **Decision:** GNU GPL v2 or later (`GPL-2.0-or-later`), replacing the former Apache-2.0 OR MIT grant for new project code.

## Motivation

The goal is a collaborative, practical broadcast encoder that anyone can use,
study, adapt, and commercially deploy. The project should remain open when
covered modified versions are distributed, rather than favoring closed-source
forks. Upstream contributions should be easy and welcome, not compelled by a
custom restriction.

## Consequences

- Commercial use, sale, private modification, and redistribution are permitted
  under the GPL. Recipients of distributed covered binaries are entitled to the
  corresponding source under applicable GPL provisions; direct upstream
  contribution is encouraged but not mandatory.
- Earlier revisions already made available under Apache-2.0 OR MIT retain
  those grants. Preserve historical attribution and third-party notices;
  confirm the rights to relicense all first-party contributions before merging.
- GPL-2.0-or-later allows selection of GPLv3 for combined works where required,
  e.g. when linking Apache-2.0-only code. Do not claim that every binary can be
  distributed under GPLv2 specifically.
- Keep cargo-deny's existing third-party allowlist and the production media
  gate (historically called Zero-GPL). The first-party crates now have explicit
  scoped exceptions. New GPL media libraries are not categorically forbidden
  by the project license, but must be reviewed, inventoried, tested, and
  accompanied by appropriate source availability before admission.
- Do not bundle proprietary NVIDIA/DeckLink/NDI SDKs; review the terms of each
  actual integration before distribution, even when host-loaded. Codec patents
  are a separate consideration.
- Before publishing or redistributing new binaries/images, verify access to
  corresponding source for recipients, including required dependency sources,
  build/install scripts and applicable third-party notices. A private GitHub
  revision or a Docker image label is not sufficient on its own. The existing
  release workflow must be reviewed for these obligations before external
  distribution; this ADR does not certify image redistribution.
- No engine functionality, codec selection, or repository visibility change
  follows from this licensing change.

See [LICENSE](../../LICENSE), [COPYRIGHT](../../COPYRIGHT),
[CONTRIBUTING](../../CONTRIBUTING.md), and [THIRD_PARTY_NOTICES](../../THIRD_PARTY_NOTICES.md).
