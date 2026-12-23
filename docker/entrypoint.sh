#!/usr/bin/env bash
# Production image entrypoint: enforces the GPU hard gate before starting the engine.
set -euo pipefail

preflight_error() {
  printf '{"level":"ERROR","operation":"preflight","error":"%s"}\n' "$1" >&2
  exit 1
}

if [[ "${BME_REQUIRE_GPU:-0}" == "1" ]]; then
  command -v nvidia-smi >/dev/null 2>&1 || preflight_error "nvidia-smi unavailable with BME_REQUIRE_GPU=1"
  nvidia-smi -L >/dev/null 2>&1 || preflight_error "NVIDIA GPU inaccessible (check Container Toolkit / cgroupfs #48)"
  if ! gst-inspect-1.0 nvcudah264enc >/dev/null 2>&1 && ! gst-inspect-1.0 nvh264enc >/dev/null 2>&1; then
    preflight_error "GStreamer NVENC plugin (nvcudah264enc/nvh264enc) unavailable"
  fi
fi

exec "$@"
