# Contributing

Bug reports, test results from real hardware, documentation, and code are all welcome. You do not need to be a Rust programmer: a log and a clear description from a real production is worth a lot.

## Where help matters most

- **Hardware we have not tested:** NVENC generations, DeckLink cards, real SRT encoders. Report the model, driver version, configuration, and what happened, including when it worked.
- **Bad networks:** SRT behavior with packet loss and jitter.
- **The [roadmap](docs/plan.md#roadmap) and the [open items of the audit](docs/audit-2026-12.md).** Open an issue before starting something large, so that nobody works twice.

## Reporting a problem

Open an issue with the version or commit, the configuration, and the engine log. **Remove stream keys, SRT passphrases, and private addresses first.** Report security problems privately to the maintainer, not in a public issue.

## Changing the code

1. Fork the repository and branch from `main`, for example `fix/srt-reconnect`.
2. Add a test that fails without your change.
3. Run the checks listed in the [README](README.md#quick-validation-local--ci). CI repeats them and tests the production image end to end; everything must pass before a merge.
4. Use [Conventional Commits](https://www.conventionalcommits.org/) in lowercase, for example `fix(engine): keep the session when audio tracks change`.
5. Open the pull request and say what changed, why, and how you tested it.

Three rules protect whoever is on air:

- Output never stops because an input or another destination failed.
- Secrets never reach logs, API answers, or the repository.
- The production image carries no GPL or nonfree codec library. The project is GPL, but its media stack stays LGPL or permissive, and CI enforces it.

## License of contributions

The project is licensed under `GPL-2.0-or-later`. By submitting a contribution you agree to license it under the same terms, and you confirm that you have the right to do so. You keep your copyright.
