# Bancada de Homologação (Degrau 0 — Experimentos E1, E2 e E3)

Scripts reproduzíveis para validar o hardware alvo (**Linux + GPU NVIDIA Pro + DeckLink SDI**) antes de promover o motor de produção (`v1.0.0`).

## 1. Pré-requisitos do Host Linux

Antes de rodar E1–E3, execute a auditoria read-only:

```bash
./bench/host_preflight.sh
```

Configurações recomendadas no host Linux de produção:
1. **Docker em `cgroupfs`** (previne `NVIDIA/nvidia-container-toolkit#48`, onde `systemctl daemon-reload` revoga `/dev/nvidia*` de containers em execução):
   - `/etc/docker/daemon.json`: `{"exec-opts": ["native.cgroupdriver=cgroupfs"]}`
   - Regra udev: `nvidia-ctk system create-dev-char-symlinks --create-all`
2. **Buffers de socket UDP (SRT/ST 2110):**
   ```bash
   sudo sysctl -w net.core.rmem_max=104857600 net.core.wmem_max=104857600
   ```
3. **DeckLink sem `--privileged`:** monte apenas `/dev/blackmagic/ioN` e `/usr/lib/libDeckLinkAPI.so:ro` (veja `e3_soak_failover.sh`).

## 2. Os 3 Experimentos e Critérios PASS / FAIL

| Exp. | Script | Objetivo | Critério de Aprovação (PASS) |
| :--- | :--- | :--- | :--- |
| **E1** | `bench/e1_nvenc_sessions.sh` | Capacidade NVENC em 8× / 16× sessões simultâneas, VRAM e resistência a `daemon-reload` (`#48`) | 100% das sessões estáveis, pico `% enc < 80%` no `nvidia-smi dmon`, zero erros `NV_ENC_ERR_*` / OOM falso positivo |
| **E2** | `bench/e2_hdr_color_vui.sh` | Caminho CUDA puro headless (sem EGL/`llvmpipe`), sinalização HDR 10-bit (`BT.2100 HLG/PQ`) e SDR (`BT.709 tv`) | `ffprobe`/`TSDuck` confirmam `primaries`/`transfer`/`matrix` exatos (sem SDR herdando `bt2020`), `BME_REQUIRE_GPU=1` verde |
| **E3** | `bench/e3_soak_failover.sh` | DeckLink sem `--privileged`, isolamento de falhas e soak 24–27 h (rollover PTS 33-bit) | Zero crescimento monotônico de FDs/RSS, `UdpRcvbufErrors == 0`, zero freeze no rollover de 26,5 h, captura DeckLink estável |

## 3. Exemplos de Execução

```bash
# 1) Build das duas imagens
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:engine .
docker build -f docker/Dockerfile.qa -t broadcast-multiencoder:qa .

# 2) E1 — 16 sessões NVENC (8x HDR + 8x SDR) por 60s
./bench/e1_nvenc_sessions.sh --image broadcast-multiencoder:engine --sessions 16 --codec h264 --seconds 60

# 3) E2 — Validação CUDA puro + VUI HDR/SDR
./bench/e2_hdr_color_vui.sh --image broadcast-multiencoder:engine --qa-image broadcast-multiencoder:qa

# 4) E3 — Soak rápido (5 min) ou completo (27 h = 97200 s)
./bench/e3_soak_failover.sh --image broadcast-multiencoder:qa --seconds 300
```
