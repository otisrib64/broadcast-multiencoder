# Development

Start in the repository root. The engine handles picture and sound. Control runs separately and talks to the engine over HTTP. See the [engine map](architecture.md#inside-the-engine) and [glossary](glossary.md).

## Set up

[CI](../.github/workflows/ci.yml) uses Rust 1.100.1. On a fresh machine with rustup, install the compiler and checks for this directory.

```bash
rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy
rustup override set 1.100.1
```

The [workspace](../Cargo.toml) needs GStreamer 1.24 or later. For the Rust checks on Ubuntu, CI installs these packages.

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-libav gstreamer1.0-plugins-bad
```

For the Python unit tests, use Python 3 with NumPy, pytest, PyYAML and jsonschema. If those packages are already installed, run the tests with that interpreter. Otherwise create a virtual environment.

```bash
python3 -m venv .venv
.venv/bin/python -m pip install numpy pytest pyyaml jsonschema
```

The live media tests also need GStreamer with Python bindings and the selected codecs, FFmpeg, ffprobe and MediaMTX. The [QA image](../docker/Dockerfile.qa) supplies them. Use Docker with Compose for the container tests.

## Build

```bash
cargo build --workspace
export PATH="${CARGO_TARGET_DIR:-target}/debug:$PATH"
bme-engine validate config/examples/program-example.yaml
bme-engine plan config/examples/program-example.yaml
bme-control --help
```

Both engine commands parse and check the file. **Plan** prints the proposed streams. **Validate** also checks whether the engine supports the requested settings. Only **run** tries to open the input and encoders. A valid GPU profile can still fail on a machine without a GPU.

### Try both services without publishing

This example uses the CPU profile and a local copy of the demo file with the standby picture path adjusted for the host. Start in a test environment with free ports and no existing service variables. The SRT input listens on UDP port 19001. Use an isolated test network.

```bash
export DEMO_SRT_IN_PORT=19001 DEMO_RTMP_URL=rtmp://127.0.0.1:1935/live
export DEMO_KEY_PT=portuguese DEMO_KEY_EN=english
mkdir -p out
sed "s|/app/config/examples/slate.png|$PWD/config/examples/slate.png|" config/examples/demo.yaml > out/local-demo.yaml
bme-engine run out/local-demo.yaml --api-bind 127.0.0.1:9100 --off-air
```

In a second terminal in the same directory, use the same build path. Each `--engine` ID must match a loaded program. Repeat the option pairs to monitor more programs.

```bash
export PATH="${CARGO_TARGET_DIR:-target}/debug:$PATH"
bme-control --bind 127.0.0.1:8080 --config out/local-demo.yaml --engine demo=http://127.0.0.1:9100
```

From a third terminal, read the cached state after the first poll.

```bash
curl --max-time 4 -fsS http://127.0.0.1:8080/api/v1/programs/demo
```

Expect an online engine with stopped destinations. Without a sender, missing input and a standby picture are expected. Stop both services with Ctrl+C. To see a moving picture, run the [demo](#demo-smoke-test).

For a network API, both services require `BME_API_TOKEN` with at least 16 visible ASCII characters and no spaces. Control sends it to the engines. Set `BME_STATE_DIR` on the engine to keep live mixes, stopped outputs and a run record across restarts.

### Container images

Build production first. QA copies its engine binary and adds test tools. Keep QA for internal testing as directed in the [image definition](../docker/Dockerfile.qa).

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa \
  --build-arg ENGINE_IMAGE=broadcast-multiencoder:engine \
  -t broadcast-multiencoder:qa .
```

The [production build](../docker/Dockerfile.engine) builds FFmpeg from source and runs the [media library check](../docker/zero-gpl-gate.sh). To repeat it and check the installed binaries, run the following.

```bash
docker run --rm broadcast-multiencoder:engine bme-zero-gpl-gate
docker run --rm broadcast-multiencoder:engine bme-engine validate config/examples/program-example.yaml
docker run --rm broadcast-multiencoder:engine bme-control --help
```

On a container without GPU access this command **should fail** at preflight, even for help.

```bash
docker run --rm -e BME_REQUIRE_GPU=1 broadcast-multiencoder:engine bme-engine --help
```

## Test

CI runs for pull requests, pushes to `main` and calls from other workflows.

### Rust workspace and config examples

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
for config in config/examples/*.yaml; do
  cargo run --locked -p bme-engine -- validate "$config" || break
done
```

With cargo-deny installed, run `cargo deny check licenses advisories sources`. The [policy](../deny.toml) lists the allowed licenses and exceptions for the four workspace crates.

### Python tooling, shell scripts, and Compose files

Use `.venv/bin/python` in place of `python3` if you installed the packages in the virtual environment. Run Bash once per file so each script gets a syntax check. The Compose checks read settings without starting containers.

```bash
python3 -m pytest -q tests
for script in docker/*.sh bench/*.sh tests/e2e/*.sh; do
  bash -n "$script" || break
done
shellcheck docker/*.sh bench/*.sh tests/e2e/*.sh
PGM1_SRT_IN_PASSPHRASE=ci-only-input-1 \
PGM2_SRT_IN_PASSPHRASE=ci-only-input-2 \
PGM3_SRT_IN_PASSPHRASE=ci-only-input-3 \
PGM4_SRT_IN_PASSPHRASE=ci-only-input-4 \
  docker compose -f docker/compose.example.yml --env-file .env.example config --quiet
docker compose -f docker/compose.demo.yml config --quiet
```

### API description

`tests/api/test_openapi.py` compares [openapi.yaml](../crates/control/openapi.yaml) with recorded answers and with its own examples. After a change of the API, [record the answers again](../tests/api/record_answers.py) and correct the description until the test passes.

### Demo smoke test

With local port 8888 available, use the production image tagged `broadcast-multiencoder:engine`. The [script](../tests/e2e/demo.sh) starts and stops the [demo stack](../docker/compose.demo.yml), so use a separate project name if a demo already exists.

```bash
COMPOSE_PROJECT_NAME=bme_tidy_docs tests/e2e/demo.sh
```

The script stops the camera, watches the engine switch to a standby picture, restarts the camera and waits for live video. It tries to decode three seconds of each RTMP stream and checks the reconnect count.

### End-to-end tests

[The runner](../tests/e2e/run.py) starts senders and receivers, runs the engine and checks recorded output. On a prepared Linux host with the debug build on your path, try three scenarios.

```bash
BME_E2E_HEIGHT=720 python3 tests/e2e/run.py --encoder x264 --jobs 2 baseline_progressive audio_mapping alarms_and_events
```

For the x264 checks in CI, use the QA image. The last two cases interrupt the input and kill a test engine.

```bash
docker run --rm --network host --user 0 \
  -e BME_E2E_OUT=/tmp/e2e/qa -e BME_E2E_HEIGHT=720 \
  broadcast-multiencoder:qa \
  python3 tests/e2e/run.py --encoder x264 baseline_progressive baseline_interlaced input_loss crash_recovery
```

The production test runs the engine in a separate container. It mounts the Docker socket and runs as root. Use only a trusted QA image on an isolated Linux test host. Both containers need to see the same files at the same paths.

```bash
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

| Option or variable | Effect |
|---|---|
| `--encoder` | Defaults to x264. OpenH264 runs without B-frames. NVENC adds H.265 and AV1 cases and needs access to a compatible GPU. |
| `--jobs` | Number of simultaneous scenarios. Start with one if CPU time is tight. |
| `--skip-thread-stall` | Removes `hanging_encoder`, `stuck_encoder` and `crash_recovery`. The first two pause threads. The third kills and restarts the engine. |
| `BME_ENGINE` | Engine command, default `bme-engine`. The runner splits it into arguments. |
| `BME_E2E_HEIGHT` | Progressive feed height, default 1080. CI uses 720. Interlaced inputs stay at 1080. |
| `BME_E2E_OUT` | Directory for feeds, logs and recordings. Defaults to `out/e2e`. Use a dedicated directory because a repeat run clears files. |
| `BME_TEST_FIXED_RATE=1` | Request a fixed SRT transport rate and check the average rate. |

See the [bench guide](../bench/README.md) for hardware and endurance tests.

## Add an E2E scenario

1. In [run.py](../tests/e2e/run.py), add a function taking `rig: Rig` and `report: Report`. Follow a similar scenario. The [rig](../tests/e2e/rig.py) owns its processes, files and ports.
2. Use [checks.py](../tests/e2e/checks.py) for shared checks. Record results with `report.check(label, ok, detail)`. For normal shutdown, `finish(report, rig)` checks the exit code and looks for the test credentials in the engine log.
3. For a new signal, see [media generators](../tests/media/). For changes to recorded packets, see [transport.py](../tests/e2e/transport.py).
4. Register the name and `(function, options)` in `scenarios(encoder)`. Options go to the rig constructor. Limit the case to encoders that support it.
5. Pass the name to `python3 tests/e2e/run.py --encoder x264`. The QA job names its scenarios explicitly. The production job runs the OpenH264 list with `--skip-thread-stall`.

## Add a configuration setting

1. Define the field and any default in [config.rs](../crates/core/src/config.rs). Put bounds and cross-field checks in [config/validation.rs](../crates/core/src/config/validation.rs). Add cases for missing, valid and invalid values. Some config tests replace exact text in the examples, including adjacent lines.
2. Resolve `*_env` names and check engine support in [settings.rs](../crates/engine/src/settings.rs). Keep secret values out of program files and test [redaction](../crates/core/src/redaction.rs).
3. Follow the signal to the code that uses the field. For example, see [SRT reception](../crates/engine/src/input/ingest/srt.rs), [DeckLink capture](../crates/engine/src/input/ingest/decklink.rs) and [encoder branches](../crates/engine/src/program/pipeline/branches.rs).
4. For live changes, update [commands and status](../crates/core/src/contracts.rs), the [engine](../crates/engine/src/engine.rs) and [control routes](../crates/control/src/api.rs). Check [destination lookup](../crates/control/src/store.rs) for destination-specific commands.
5. Update the [examples](../config/examples/), [configuration guide](configuration.md), [API guide](api.md) and [OpenAPI description](../crates/control/openapi.yaml) where relevant. Test the request and response shapes separately from route coverage.

## Add an alarm

1. Add the code, spelling and raise delay in [alarms.rs](../crates/core/src/alarms.rs). Engine conditions use Unix time for the reported start. The alarm book uses elapsed time for delays, so changing the system clock cannot end an alarm early.
2. For an engine problem, add the condition and any required [status fields](../crates/core/src/contracts.rs). For a control problem, follow `EngineUnreachable` in the [program summary](../crates/control/src/lib.rs) and [event handling](../crates/control/src/store.rs).
3. Test the first report, escalation and clearing. The engine waits three seconds before clearing a raised alarm. [Metrics](../crates/control/src/metrics.rs) read the active alarms from each program.
4. Check [API integration](../crates/control/tests/api_integration.rs), update the [OpenAPI codes](../crates/control/openapi.yaml) and document the [alarm](api.md#alarms) and [recovery steps](troubleshooting.md).
