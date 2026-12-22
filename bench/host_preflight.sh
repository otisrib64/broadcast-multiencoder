#!/usr/bin/env bash
# Auditoria read-only de pré-requisitos do host Linux para bancada E1-E3.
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
    ok "Docker CgroupDriver=cgroupfs (protegido contra nvidia-container-toolkit#48)"
  else
    warn "Docker CgroupDriver=${cgroup_drv} — recomendado 'cgroupfs' para evitar revogação de GPU em systemctl daemon-reload (#48)"
  fi
else
  fail "docker não encontrado no PATH"
fi

if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; then
  ok "GPU NVIDIA detectada: $(nvidia-smi --query-gpu=name,driver_version,memory.total --format=csv,noheader | paste -sd '; ' -)"
else
  warn "nvidia-smi indisponível ou sem GPU NVIDIA neste host (E1/E2 NVENC exigem host com GPU)"
fi

if ls /dev/blackmagic/io* >/dev/null 2>&1; then
  ok "Dispositivos DeckLink detectados: $(ls /dev/blackmagic/io* | paste -sd ' ' -)"
else
  warn "Nenhum /dev/blackmagic/io* encontrado (necessário apenas para testes SDI no E3)"
fi

if [[ -r /proc/sys/net/core/rmem_max && -r /proc/sys/net/core/wmem_max ]]; then
  rmem=$(cat /proc/sys/net/core/rmem_max)
  wmem=$(cat /proc/sys/net/core/wmem_max)
  if (( rmem >= 104857600 && wmem >= 104857600 )); then
    ok "sysctl UDP buffers OK (rmem_max=${rmem}, wmem_max=${wmem})"
  else
    warn "sysctl UDP buffers baixos (rmem_max=${rmem}, wmem_max=${wmem}; recomendado >= 104857600)"
  fi
fi

nofile=$(ulimit -n)
if [[ "$nofile" == "unlimited" ]] || (( nofile >= 65536 )); then
  ok "ulimit -n = ${nofile}"
else
  warn "ulimit -n = ${nofile} (recomendado >= 65536 para 8 instâncias 24/7)"
fi

echo "=== Resumo: ${fail} falhas, ${warn} avisos ==="
(( fail == 0 ))
