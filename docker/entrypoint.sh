#!/usr/bin/env bash
# Entrypoint da imagem de produção: aplica hard-gate GPU/CUDA antes de iniciar o motor.
set -euo pipefail

export GST_REGISTRY="${GST_REGISTRY:-/tmp/gst-registry.bin}"

if [[ "${BME_REQUIRE_GPU:-0}" == "1" ]]; then
  if ! command -v nvidia-smi >/dev/null 2>&1; then
    echo '{"level":"ERROR","operation":"preflight","error":"nvidia-smi indisponível com BME_REQUIRE_GPU=1"}' >&2
    exit 1
  fi
  if ! nvidia-smi -L >/dev/null 2>&1; then
    echo '{"level":"ERROR","operation":"preflight","error":"GPU NVIDIA inacessível (verifique Container Toolkit / cgroupfs #48)"}' >&2
    exit 1
  fi
  if ! gst-inspect-1.0 nvcudah264enc >/dev/null 2>&1 && ! gst-inspect-1.0 nvh264enc >/dev/null 2>&1; then
    echo '{"level":"ERROR","operation":"preflight","error":"plugin GStreamer NVENC (nvcudah264enc/nvh264enc) indisponível"}' >&2
    exit 1
  fi
  if [[ -n "${GL_RENDERER:-}" ]] && echo "${GL_RENDERER}" | grep -qiE 'llvmpipe|softpipe|mesa'; then
    echo '{"level":"ERROR","operation":"preflight","error":"fallback software GL detectado (llvmpipe/Mesa proibido)"}' >&2
    exit 1
  fi
fi

if [[ $# -eq 0 ]]; then
  exec gst-inspect-1.0 --version
fi

exec "$@"
