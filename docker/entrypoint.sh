#!/usr/bin/env bash
# Production image entrypoint: enforces the GPU hard gate before starting the engine.
# Installed as /usr/local/bin/bme-entrypoint in docker/Dockerfile.engine (runs as UID 10001).
# Uses `exec "$@"` so the engine becomes PID 1 and receives SIGTERM directly.
# Blind spot: checks only nvidia-smi listing and GStreamer element presence, not free NVENC
# sessions or whether encoding a frame actually succeeds.
set -euo pipefail

# Emit a structured JSON error matching engine log format and abort container startup.
preflight_error() {
  printf '{"level":"ERROR","operation":"preflight","error":"%s"}\n' "$1" >&2
  exit 1
}

# Matches the NVENC factory search order in crates/engine/src/program/encoder.rs.
if [[ "${BME_REQUIRE_GPU:-0}" == "1" ]]; then
  command -v nvidia-smi >/dev/null 2>&1 || preflight_error "nvidia-smi unavailable with BME_REQUIRE_GPU=1"
  nvidia-smi -L >/dev/null 2>&1 || preflight_error "NVIDIA GPU inaccessible (check Container Toolkit / cgroupfs #48)"
  if ! gst-inspect-1.0 nvcudah264enc >/dev/null 2>&1 && ! gst-inspect-1.0 nvh264enc >/dev/null 2>&1; then
    preflight_error "GStreamer NVENC plugin (nvcudah264enc/nvh264enc) unavailable"
  fi
fi

exec "$@"
