#!/usr/bin/env bash
# Read-only Linux host prerequisites audit: see docs/hardware.md.
# Checks Docker cgroup driver, NVIDIA GPU family, DeckLink connectors, host GStreamer
# plugins, UDP socket buffer limits, and open-file limits. Exits 0 if `fail == 0`
# (warnings do not fail the script). Does not verify Container Toolkit inside Docker,
# Video Codec SDK version, DeckLink driver/duplex profile, or PCIe link width under load.
set -euo pipefail

warn=0
fail=0

# Helpers print status lines and increment `warn`/`fail` counters (functions and variables use separate namespaces).
ok()   { printf "[OK]   %s\n" "$1"; }
warn() { printf "[WARN] %s\n" "$1"; warn=$((warn + 1)); }
fail() { printf "[FAIL] %s\n" "$1"; fail=$((fail + 1)); }

echo "=== Host Preflight — broadcast-multiencoder ==="
uname -a
if [[ -r /etc/os-release ]]; then
  # shellcheck disable=SC1091
  source /etc/os-release
  echo "OS: ${PRETTY_NAME:-unknown}"
fi

if command -v systemd-detect-virt >/dev/null 2>&1; then
  virt=$(systemd-detect-virt || true)
  if [[ "$virt" == "kvm" || "$virt" == "qemu" ]]; then
    ok "Virtualization=${virt} (check that the GPU is passed through)"
  else
    echo "Virtualization: ${virt:-none}"
  fi
fi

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
  gpu_info=$(nvidia-smi --query-gpu=name,driver_version,memory.total,pcie.link.gen.current,pcie.link.width.current --format=csv,noheader | paste -sd '; ' -)
  ok "NVIDIA GPU detected: ${gpu_info}"
  if echo "$gpu_info" | grep -qiE 'RTX 40|L4|L40|Ada'; then
    warn "Ada Lovelace GPU detected: no native hardware 4:2:2 or field-based interlaced NVENC (see docs/hardware.md#1080i)"
  elif echo "$gpu_info" | grep -qiE 'RTX 50|RTX PRO|B100|B200|Blackwell'; then
    ok "Blackwell-class GPU detected: verify Video Codec SDK >= 13.0 and GStreamer nvcodec 4:2:2/interlaced support empirically"
  fi
else
  warn "nvidia-smi unavailable or no NVIDIA GPU on this host (E1/E2/E4 NVENC require a GPU host)"
fi

if ls /dev/blackmagic/io* >/dev/null 2>&1; then
  io_devs=(/dev/blackmagic/io*)
  ok "DeckLink devices detected (${#io_devs[@]} connectors): ${io_devs[*]}"
else
  warn "No /dev/blackmagic/io* found (required for DeckLink Duo 2 / Quad 2 SDI tests in E3)"
fi

if command -v gst-inspect-1.0 >/dev/null 2>&1; then
  for elem in nvcudah264enc nvh264enc nvh265enc fallbackswitch audiomixer; do
    if gst-inspect-1.0 "$elem" >/dev/null 2>&1; then
      ok "Host GStreamer element available: ${elem}"
    else
      warn "Host GStreamer element absent: ${elem} (OK if running strictly inside Docker)"
    fi
  done
fi

# Recommended minimum kernel UDP buffer sizes (bytes; 100 MiB) for SRT packet bursts.
if [[ -r /proc/sys/net/core/rmem_max && -r /proc/sys/net/core/wmem_max ]]; then
  rmem=$(cat /proc/sys/net/core/rmem_max)
  wmem=$(cat /proc/sys/net/core/wmem_max)
  if (( rmem >= 104857600 && wmem >= 104857600 )); then
    ok "sysctl UDP buffers OK (rmem_max=${rmem}, wmem_max=${wmem})"
  else
    warn "sysctl UDP buffers are low (rmem_max=${rmem}, wmem_max=${wmem}; recommended >= 104857600)"
  fi
fi

# Recommended minimum soft open-file limit for multi-instance 24/7 operation (sockets + pipes + media fds).
nofile=$(ulimit -n)
if [[ "$nofile" == "unlimited" ]] || (( nofile >= 65536 )); then
  ok "ulimit -n = ${nofile}"
else
  warn "ulimit -n = ${nofile} (recommended >= 65536 for multi-instance 24/7 operation)"
fi

echo "=== Summary: ${fail} failures, ${warn} warnings ==="
(( fail == 0 ))
