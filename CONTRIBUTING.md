# Contributing

Bug reports, test results from real hardware, documentation, and code are all welcome, in English or Portuguese. You do not need to be a Rust programmer: a log and a clear description from a real production is worth a lot.

## Where help matters most

- **Hardware we have not tested:** other NVIDIA cards, real SRT encoders and receivers. Report the model, driver version, configuration, and what happened, including when it worked.
- **Bad networks:** SRT behavior with packet loss and jitter.
- **The [roadmap and known limitations](docs/roadmap.md).** Open an issue before starting something large, so that nobody works twice.

## Reporting a problem

Open an issue with the version or commit, the configuration, and the engine log. **Remove stream keys, SRT passphrases, and private addresses first.** Report security problems [privately](SECURITY.md).

## Changing the code

1. Fork the repository and branch from `main`, for example `fix/srt-reconnect`.
2. Add a test that fails without your change.
3. Follow the [development guide](docs/development.md#test) to set up your environment and run all checks. CI repeats them and tests the production image end to end; everything must pass before a merge.
4. Use [Conventional Commits](https://www.conventionalcommits.org/) in lowercase, for example `fix(engine): keep the session when audio tracks change`.
5. Open the pull request and say what changed, why, and how you tested it.

Three rules protect whoever is on air:

- Output never stops because an input or another destination failed.
- Secrets never reach logs, API answers, or the repository.
- The production image carries no GPL or nonfree codec library. The project is GPL, but its media stack stays LGPL or permissive, and CI enforces it.

## Map of the repository

| Where | Start here |
|---|---|
| [crates/engine](crates/engine/src/) | Follow a signal from capture to delivery in the [engine map](docs/architecture.md#inside-the-engine) |
| [crates/control](crates/control/src/) | HTTP routes, engine polling, commands and metrics |
| [crates/core](crates/core/src/) | Program files, validation and shared command and status types |
| [crates/service](crates/service/src/) | Authentication, logging, event history and shutdown |
| [config/examples](config/examples/) and [docker](docker/) | Sample programs, images and Compose files |
| [tests/media](tests/media/) | Generate test signals and measure channel identity and sync |
| [tests/e2e](tests/e2e/) | Choose a scenario in [run.py](tests/e2e/run.py), see the processes in [rig.py](tests/e2e/rig.py) and the assertions in [checks.py](tests/e2e/checks.py) |
| [bench](bench/README.md) | Qualify a host and compare encoders |
| [docs](docs/README.md) | Operating guides, [development](docs/development.md), [glossary](docs/glossary.md), [troubleshooting](docs/troubleshooting.md), API, design decisions and results |

## License of contributions

The project is licensed under `GPL-2.0-or-later`. By submitting a contribution you agree to license it under the same terms, and you confirm that you have the right to do so. You keep your copyright.
