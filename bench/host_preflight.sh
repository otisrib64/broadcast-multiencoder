#!/usr/bin/env bash
# Read-only Linux host prerequisites audit for bench experiments E1–E3.
set -euo pipefail

warn=0
fail=0

ok()   { printf "[OK]   %s\n" "$1"; }
warn() { printf "[WARN] %s\n" "$1"; warn=$((warn + 1)); }
fail() { printf "[FAIL] %s\n" "$1"; fail=$((fail + 1)); }

echo "=== Host Preflight — broadcast-multiencoder ==="
uname -a

if command -v docker >/dev/null 2>&1; then
  cgroup_drv=$(docker info --format '{{.CgroupDriver}}' 2>/dev/null || echo "unknown")
  if [[ "$cgroup_drv" == "cgroupfs" ]]; then
    ok "Docker CgroupDriver=cgroupfs (protected against nvidia-container-toolkit#48)"
  else
    warn "Docker CgroupDriver=${cgroup_drv} — 'cgroupfs' is recommended to prevent GPU revocation on systemctl daemon-reload (#48)"
  fi
else
  fail "docker not found in PATH"
fi

if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; then
  ok "NVIDIA GPU detected: $(nvidia-smi --query-gpu=name,driver_version,memory.total --format=csv,noheader | paste -sd '; ' -)"
else
  warn "nvidia-smi unavailable or no NVIDIA GPU on this host (E1/E2 NVENC require a GPU host)"
fi

if ls /dev/blackmagic/io* >/dev/null 2>&1; then
  ok "DeckLink devices detected: $(ls /dev/blackmagic/io* | paste -sd ' ' -)"
else
  warn "No /dev/blackmagic/io* found (only required for SDI tests in E3)"
fi

if [[ -r /proc/sys/net/core/rmem_max && -r /proc/sys/net/core/wmem_max ]]; then
  rmem=$(cat /proc/sys/net/core/rmem_max)
  wmem=$(cat /proc/sys/net/core/wmem_max)
  if (( rmem >= 104857600 && wmem >= 104857600 )); then
    ok "sysctl UDP buffers OK (rmem_max=${rmem}, wmem_max=${wmem})"
  else
    warn "sysctl UDP buffers are low (rmem_max=${rmem}, wmem_max=${wmem}; recommended >= 104857600)"
  fi
fi

nofile=$(ulimit -n)
if [[ "$nofile" == "unlimited" ]] || (( nofile >= 65536 )); then
  ok "ulimit -n = ${nofile}"
else
  warn "ulimit -n = ${nofile} (recommended >= 65536 for 8x 24/7 instances)"
fi

echo "=== Summary: ${fail} failures, ${warn} warnings ==="
(( fail == 0 ))
