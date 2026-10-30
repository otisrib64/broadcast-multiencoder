#!/usr/bin/env python3
"""Confere que vários destinos carregam o MESMO bitstream de vídeo (um único encode).

Compara o hash de cada pacote de vídeo (ffmpeg framemd5 com -c copy). Destinos
podem começar em keyframes diferentes; o critério é a fração de pacotes do menor
arquivo presentes em todos os outros.
"""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path
from typing import Final

FRACAO_MINIMA: Final[float] = 0.95
TIMEOUT_SEGUNDOS: Final[int] = 120


def fracao_comum(conjuntos: list[set[str]]) -> float:
    menor = min(conjuntos, key=len)
    if not menor:
        return 0.0
    comuns = set.intersection(*conjuntos)
    return len(comuns) / len(menor)


def hashes_de_video(caminho: Path) -> set[str]:
    processo = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-i", str(caminho), "-map", "0:v:0",
         "-c", "copy", "-f", "framemd5", "-"],
        capture_output=True, text=True, timeout=TIMEOUT_SEGUNDOS,
    )
    if processo.returncode != 0:
        raise RuntimeError(f"hash do vídeo de {caminho}: {processo.stderr.strip()[-300:]}")
    linhas = (linha for linha in processo.stdout.splitlines() if linha and not linha.startswith("#"))
    # stream, dts, pts, duração, tamanho, hash do pacote[, side data...]
    return {linha.split(",")[5].strip() for linha in linhas}


def main() -> int:
    caminhos = [Path(argumento) for argumento in sys.argv[1:]]
    if len(caminhos) < 2:
        print("uso: comparar_video.py ARQUIVO ARQUIVO [...]", file=sys.stderr)
        return 2
    try:
        conjuntos = [hashes_de_video(caminho) for caminho in caminhos]
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"erro: {error}", file=sys.stderr)
        return 2
    fracao = fracao_comum(conjuntos)
    print(f"Pacotes de vídeo idênticos entre {len(caminhos)} destinos: {fracao:.1%} "
          f"(pacotes por destino: {[len(c) for c in conjuntos]})")
    return 0 if fracao >= FRACAO_MINIMA else 1


if __name__ == "__main__":
    raise SystemExit(main())
