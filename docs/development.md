# Development

This guide covers local setup, builds, test gates, and the files to edit for common changes. For how the engine works internally, see [Architecture](architecture.md#inside-the-engine). For broadcast and project terms, see the [glossary](glossary.md).

## Set up

CI pins Rust `1.100.1` in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) (and [`docker/Dockerfile.engine`](../docker/Dockerfile.engine) builds with the same version). The workspace requires GStreamer 1.24 or later ([`Cargo.toml`](../Cargo.toml)).

Install the Rust toolchain and components used by CI:

```bash
rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy
rustup default 1.100.1
```

Install the GStreamer headers and runtime decoders required by workspace tests (Ubuntu package names from CI):

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-libav gstreamer1.0-plugins-bad
```

For the Python media analyzer tests, install Python 3 with `numpy` and `pytest`:

```bash
python3 -m venv .venv
.venv/bin/pip install numpy pytest
```

For the end-to-end tests and container builds, install Docker with the Compose plugin. Optionally install `shellcheck` (for shell script checks) and `cargo-deny` (for license, advisory, and source checks).

## Build

Build all four workspace crates (`bme-core`, `bme-engine`, `bme-service`, `bme-control`):

```bash
cargo build --workspace
```

The release profile enables `panic = "abort"` and `lto = "thin"` so a panicking media thread ends the process for restart instead of leaving a broken program on air ([`Cargo.toml`](../Cargo.toml)).

Run the engine CLI (replace `bme-engine` with `cargo run -p bme-engine --` or `./target/debug/bme-engine` if not installed on `PATH`):

```bash
bme-engine validate <config.yaml>
bme-engine plan <config.yaml>
bme-engine run <config.yaml> [--api-bind 127.0.0.1:9100] [--off-air]
```

- `--off-air` starts with every destination stopped until an API command starts it.
- `BME_API_TOKEN` (at least 16 printable ASCII non-space characters) is required to bind beyond loopback.
- `BME_STATE_DIR` stores live audio mapping changes, stopped destinations, and the previous run record across restarts.

Run the control API CLI (or `cargo run -p bme-control --`):

```bash
bme-control [--bind 127.0.0.1:8080] --config <program.yaml>... --engine <program-id>=http://host:port...
```

- `--config` and `--engine` may be repeated. Every `--engine` ID must match a loaded config.
- `BME_API_TOKEN` is required to bind beyond loopback and is forwarded to each engine.

Matched local example (two terminals, loopback only, no token required):

```bash
bme-engine run config/examples/program-example.yaml --api-bind 127.0.0.1:9100
bme-control --bind 127.0.0.1:8080 --config config/examples/program-example.yaml --engine pgm1=http://127.0.0.1:9100
```

Build the production and QA container images:

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa \
  --build-arg ENGINE_IMAGE=broadcast-multiencoder:engine \
  -t broadcast-multiencoder:qa .
```

The production image ([`Dockerfile.engine`](../docker/Dockerfile.engine)) rebuilds an LGPL-only FFmpeg from source and installs [`docker/zero-gpl-gate.sh`](../docker/zero-gpl-gate.sh) as `/usr/local/bin/bme-zero-gpl-gate`, running it during build so no GPL or nonfree codec library enters the image. Never redistribute the QA image: it includes GPL test tools (`x264enc`, `ffmpeg`) and MediaMTX (an open-source local SRT/RTMP media server used for demo and tests).

Verify the Zero-GPL gate and CLI binaries inside the production image:

```bash
docker run --rm broadcast-multiencoder:engine bme-zero-gpl-gate
docker run --rm broadcast-multiencoder:engine bme-engine validate config/examples/program-example.yaml
docker run --rm broadcast-multiencoder:engine bme-control --help
```

To confirm the GPU hard gate refuses startup on a host without a GPU:

```bash
docker run --rm -e BME_REQUIRE_GPU=1 broadcast-multiencoder:engine bme-engine --help
```

## Test

CI runs these gates on every push and pull request ([`.github/workflows/ci.yml`](../.github/workflows/ci.yml)).

### Rust workspace and config examples

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
for config in config/examples/*.yaml; do
  cargo run --locked -p bme-engine -- validate "$config"
done
cargo deny check licenses advisories sources
```

[`deny.toml`](../deny.toml) restricts third-party crates to permissive licenses (plus `MPL-2.0`, a weak copyleft license) and allows `GPL-2.0-or-later` only for this repository's four crates.

### Python tooling, shell scripts, and Compose files

```bash
.venv/bin/pytest -q tests
bash -n docker/*.sh bench/*.sh tests/e2e/*.sh
shellcheck docker/*.sh bench/*.sh tests/e2e/*.sh
# `config --quiet` checks Compose syntax and variable interpolation only; it does not start containers.
PGM1_SRT_IN_PASSPHRASE=ci-only-input-1 \
PGM2_SRT_IN_PASSPHRASE=ci-only-input-2 \
PGM3_SRT_IN_PASSPHRASE=ci-only-input-3 \
PGM4_SRT_IN_PASSPHRASE=ci-only-input-4 \
  docker compose -f docker/compose.example.yml --env-file .env.example config --quiet
docker compose -f docker/compose.demo.yml config --quiet
```

### Demo smoke test

With the production image tagged `broadcast-multiencoder:engine`:

```bash
tests/e2e/demo.sh
```

The script brings up [`docker/compose.demo.yml`](../docker/compose.demo.yml), checks `live` → `slate` → `live` when the simulated camera stops and restarts, decodes 3 seconds from both RTMP streams, and verifies no destination reconnected.

### End-to-end tests

[`tests/e2e/run.py`](../tests/e2e/run.py) spawns real SRT and RTMP peers, runs `bme-engine`, injects failures, and verifies the recorded outputs:

```bash
# QA image with x264 (progressive, B-frames, and 1080i)
docker run --rm --network host --user 0 \
  -e BME_E2E_OUT=/tmp/e2e/qa -e BME_E2E_HEIGHT=720 \
  broadcast-multiencoder:qa \
  python3 tests/e2e/run.py --encoder x264 baseline_progressive baseline_interlaced input_loss crash_recovery

# Production image with OpenH264.
# `--user 0` and `-v /var/run/docker.sock` let the QA container invoke `docker run` to spawn the
# production engine container; `run.py` populates IN_PORT, IN_URL, IN_PASS, SRT_URL, SRT_PASS,
# RTMP_URL, RTMP_KEY, BME_API_TOKEN, and BME_STATE_DIR.
# CI passes `--skip-thread-stall` to skip `ptrace` thread-stall tests (attaching/pausing an encoder
# thread to simulate a hang; restricted on default CI runners) and `crash_recovery`.
mkdir -p /tmp/e2e
docker run --rm --network host --user 0 \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v "$(command -v docker):/usr/bin/docker:ro" \
  -v /tmp/e2e:/tmp/e2e \
  -e BME_E2E_OUT=/tmp/e2e/production -e BME_E2E_HEIGHT=720 \
  -e BME_ENGINE="docker run --rm --network host -v /tmp/e2e:/tmp/e2e -e IN_PORT -e IN_URL -e IN_PASS -e SRT_URL -e SRT_PASS -e RTMP_URL -e RTMP_KEY -e BME_API_TOKEN -e BME_STATE_DIR broadcast-multiencoder:engine bme-engine" \
  broadcast-multiencoder:qa \
  python3 tests/e2e/run.py --encoder openh264 --skip-thread-stall
```

Useful `run.py` options and environment variables:

| Option or variable | Default | Purpose |
|---|---|---|
| `--encoder` | `x264` | Choose `x264`, `openh264`, or `nvenc`. Controls which scenarios register and whether B-frames or interlaced preserve are enabled. Pass `--gpus all` (NVIDIA Container Toolkit) when running `nvenc` in the QA container |
| `--jobs` | `1` | Run multiple scenarios in parallel; each needs about 3 CPU cores |
| `--skip-thread-stall` | off | Skip `hanging_encoder` (pauses `encode0:src` 150 ms to verify `output_buffer` smoothing), `stuck_encoder` (pauses `encode0:src` 20 s to verify watchdog exit within 10 s), and `crash_recovery` (`SIGKILL` restart, corrupt stop-state file, and `stay_off_air` checks) |
| `BME_ENGINE` | `bme-engine` | Engine binary or wrapper command line (split with `shlex.split`) |
| `BME_E2E_HEIGHT` | `1080` | Progressive feed height; CI uses `720` on small runners. Interlaced scenarios always use `1080i` |
| `BME_E2E_OUT` | `out/e2e` | Directory for cached synthetic feeds, logs, and recordings |
| `BME_TEST_FIXED_RATE` | unset | Set to `1` to add a constant `transport_bitrate_kbps` muxrate to the SRT output and assert average muxrate in `check_transport` |

Hardware qualification (NVENC, combinations, far-end, density, endurance, HDR VUI, and picture quality) is documented in [`bench/README.md`](../bench/README.md).

## Add an E2E scenario

End-to-end scenarios live under [`tests/e2e/`](../tests/e2e/). Edit these files in order:

1. **Test signal (only if needed):** add a generator or analyzer in [`tests/media/`](../tests/media/), or add a feed rewrite helper in [`tests/e2e/transport.py`](../tests/e2e/transport.py) and a caching wrapper in [`tests/e2e/rig.py`](../tests/e2e/rig.py). Cached feeds stay under `BME_E2E_OUT`.
2. **Checks (only if needed):** add shared assertions in [`tests/e2e/checks.py`](../tests/e2e/checks.py). Every check calls `report.check(label, ok, detail)` instead of raising, so all checks in a scenario run and report together.
3. **Scenario function:** add `def my_scenario(rig: Rig, report: Report) -> None` in [`tests/e2e/run.py`](../tests/e2e/run.py). Use `rig` helpers (`on_air`, `start_sender`, `wait_live`, `command`, `request`, `signal`, `events`) and finish with `finish(report, rig)` to verify a clean `SIGTERM` exit and zero secret leaks in `engine.log`.
4. **Register the scenario:** add an entry to `available` in `scenarios(encoder)` in [`tests/e2e/run.py`](../tests/e2e/run.py) as `(fn, rig_kwargs)`.
   - `rig_kwargs` passes keyword options to `Rig.__init__` (`interlaced`, `deinterlace`, `bframes`, `recovery_ms`, `record_rtmp`, `network`, `has_rollover`, `is_contribution`, `calls_sender`, `is_output_listener`, `keeps_state`, `srt_codec`, `rtmp_codec`, `channels`).
   - Gate encoder-specific scenarios with `if encoder == "nvenc":`, `if encoder == "x264":`, or `if bframes:`. OpenH264 sets `bframes = 0`.
   - Each scenario gets an isolated block of 10 consecutive TCP/UDP ports starting at `BASE_PORT` (`21000`).
5. **Run it:** `python3 tests/e2e/run.py --encoder <enc> my_scenario`. Run inside the QA image unless `gst-launch-1.0`, `mediamtx`, `ffmpeg`/`ffprobe`, `numpy`, and `x264` (if needed) are installed on the host.
6. **CI (if it should run automatically):** the production OpenH264 step runs every scenario registered for `openh264` except those removed by `--skip-thread-stall`. The QA `x264` step in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) names its scenarios explicitly; add your scenario name there if it requires `x264` (B-frames or interlaced preserve).

## Add a configuration setting

Configuration is parsed with `#[serde(deny_unknown_fields)]`, so typos fail at startup. Edit these files in order:

1. **Schema, default, and validation:** add the field (with `#[serde(default)]` or `#[serde(default = "...")]` if optional) to the right struct in [`crates/core/src/config.rs`](../crates/core/src/config.rs), and validate its bounds in `validate*`. Optional defaulted fields keep `config_version: 1` (`SUPPORTED_CONFIG_VERSION`); bump the version only for a breaking schema change that rejects existing v1 files.
2. **Re-export (if adding a new public type):** re-export it from [`crates/core/src/lib.rs`](../crates/core/src/lib.rs).
3. **Secrets and URIs (if sensitive):** follow the `*_env` pattern so secret values never appear in YAML. Update [`crates/core/src/redaction.rs`](../crates/core/src/redaction.rs) if introducing a new secret URI pattern, and add verbatim redaction in [`crates/engine/src/settings.rs`](../crates/engine/src/settings.rs) (`Redactor` / `embedded_secrets`).
4. **Engine support check and env resolution:** update `ensure_supported` or `ensure_encoder_settings` in [`crates/engine/src/settings.rs`](../crates/engine/src/settings.rs) to fail closed if any encoder, protocol, or host cannot honor the setting. Resolve any new `*_env` variable there.
5. **Consume the setting:** read it from the appropriate module under [`crates/engine/src/`](../crates/engine/src/) (`input/`, `program/`, `output/`, or `state/`). See the [engine map](architecture.md#inside-the-engine).
6. **API exposure (if readable in status or changeable live):**
   - Update `EngineStatus` or `EngineCommand` in [`crates/core/src/contracts.rs`](../crates/core/src/contracts.rs).
   - Handle the command in [`crates/engine/src/engine.rs`](../crates/engine/src/engine.rs). In [`crates/engine/src/api.rs`](../crates/engine/src/api.rs), `wait_for_stops` waits for disk **only** on stop-state commands (`Start`, `Stop`, `Destination`); audio-mapping commands (`SetGain`, `SetAudioMapping`, `ResetAudioMapping`) intentionally skip the disk wait so emergency mutes never block on storage.
   - Add or update the route in [`crates/control/src/api.rs`](../crates/control/src/api.rs) (and `target_destinations` in [`crates/control/src/store.rs`](../crates/control/src/store.rs) if it targets a destination).
   - Update [`crates/control/openapi.yaml`](../crates/control/openapi.yaml) and [`docs/api.md`](api.md). The integration test `serves_every_operation_of_the_openapi_document` in [`crates/control/tests/api_integration.rs`](../crates/control/tests/api_integration.rs) runs under `cargo test --workspace` and checks that every OpenAPI operation is wired in the router.
7. **Examples and docs:** update affected files in [`config/examples/`](../config/examples/) (CI runs `bme-engine validate` on every file there) and document the field in [`docs/configuration.md`](configuration.md). Add unit tests in `crates/core` and `crates/engine`.

## Add an alarm

`bme-engine` evaluates alarm conditions every `250 ms` (`ALARM_INTERVAL_MS` in [`crates/engine/src/engine.rs`](../crates/engine/src/engine.rs)) using a monotonic clock so wall-clock jumps never trigger or clear alarms. `bme-control` separately emits `engine_unreachable` when an engine stops answering.

Edit these files in order:

1. **Alarm definition and rules:** in [`crates/core/src/alarms.rs`](../crates/core/src/alarms.rs):
   - Add a variant to `AlarmCode`.
   - Add its snake_case string in `AlarmCode::as_str`.
   - Set its hold time in `AlarmCode::raise_after_ms` (`0` when the engine already confirmed the condition before reporting it).
   - Emit the condition from `conditions(status, now_ms)` with the right `Severity` (`Warning` or `Critical`), optional `destination`, redacted `reason`, and `since_ms: now_ms`. For a **control-sourced** alarm (not reported by the engine), skip `conditions(...)` and go to Step 3.
   - Add unit tests in `crates/core/src/alarms.rs` covering raise, escalation, and clear behavior (conditions clear after `CLEAR_AFTER_MS = 3_000 ms`).
2. **Status field (if needed):** if `conditions` needs new telemetry from the engine, add the field to `EngineStatus` (with `#[serde(default)]` for compatibility with older engines) in [`crates/core/src/contracts.rs`](../crates/core/src/contracts.rs) and populate it in `Engine::status` in [`crates/engine/src/engine.rs`](../crates/engine/src/engine.rs).
3. **Control-sourced alarm (only if not engine-sourced):** synthesize it in `ProgramSummary::alarms` in [`crates/control/src/lib.rs`](../crates/control/src/lib.rs) and emit `alarm_raised` / `alarm_cleared` transitions in [`crates/control/src/store.rs`](../crates/control/src/store.rs), matching `EngineUnreachable`.
4. **Prometheus metrics:** no change is required in [`crates/control/src/metrics.rs`](../crates/control/src/metrics.rs). `active_alarms` renders every item from `ProgramSummary::alarms()` automatically under `bme_alarm_active` using `alarm.code.as_str()`, `alarm.severity.as_str()`, and `alarm.destination`.
5. **OpenAPI contract:** add the new snake_case code to `components.schemas.Alarm.properties.code.enum` in [`crates/control/openapi.yaml`](../crates/control/openapi.yaml).
6. **Tests:** extend [`crates/control/tests/api_integration.rs`](../crates/control/tests/api_integration.rs) if control API serialization, event forwarding, or Prometheus labels need coverage.
7. **Docs:** document the new code, severity, and meaning in [Alarms](api.md#alarms) and add operator recovery steps in [Troubleshooting](troubleshooting.md).
