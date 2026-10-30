#!/usr/bin/env python3
"""Verifica a cadência real do vídeo H.264: timing do VUI e jitter dos PTS.

O r_frame_rate do ffprobe é uma heurística que vira 60/1 com jitter de 1 tick de
90 kHz; o receptor usa o VUI e os timestamps, que é o que este script confere.
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from typing import Final

TICKS_90KHZ: Final[int] = 90_000
# 1 ms (90 ticks): no início de uma entrada SRT ao vivo, o tsdemux corrige o skew de
# relógio e encurta alguns frames em até ~0,3 ms (medido em 29/10). Isso fica muito
# abaixo de 1 frame; re-temporizar a saída em cadência exata é item do motor definitivo.
TOLERANCIA_TICKS: Final[float] = 90.0
TIMEOUT_SEGUNDOS: Final[int] = 120
# PTS do MPEG-TS tem 33 bits e dá a volta; o offset de 1000 h do x264enc faz isso acontecer.
CICLO_PTS: Final[int] = 2**33
PADRAO_VUI: Final[re.Pattern[str]] = re.compile(r"\b(num_units_in_tick|time_scale)\b.*=\s*(\d+)")


class ErroMidia(RuntimeError):
    pass


@dataclass(frozen=True)
class Cadencia:
    taxa_vui: Fraction
    maior_desvio_ticks: float

    def ok(self, taxa_esperada: Fraction, tolerancia_ticks: float = TOLERANCIA_TICKS) -> bool:
        return self.taxa_vui == taxa_esperada and self.maior_desvio_ticks <= tolerancia_ticks


def taxa_do_vui(num_units_in_tick: int, time_scale: int) -> Fraction:
    # H.264: cada quadro dura 2 ticks (um por campo), mesmo em progressivo.
    return Fraction(time_scale, 2 * num_units_in_tick)


def desembrulhar(pts: list[int]) -> list[int]:
    """Converte PTS de 33 bits (em ordem de arquivo) numa sequência contínua."""
    if not pts:
        return []
    continuos = [pts[0]]
    for anterior, atual in zip(pts, pts[1:]):
        delta = (atual - anterior) % CICLO_PTS
        if delta >= CICLO_PTS // 2:
            delta -= CICLO_PTS
        continuos.append(continuos[-1] + delta)
    return continuos


def maior_desvio_ticks(pts: list[int], taxa: Fraction) -> float:
    periodo = TICKS_90KHZ / taxa
    ordenados = sorted(desembrulhar(pts))
    deltas = (b - a for a, b in zip(ordenados, ordenados[1:]))
    return max((abs(float(delta - periodo)) for delta in deltas), default=0.0)


def executar(comando: list[str], operacao: str) -> str:
    try:
        processo = subprocess.run(comando, capture_output=True, text=True, timeout=TIMEOUT_SEGUNDOS)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ErroMidia(f"{operacao}: {error}") from error
    if processo.returncode != 0:
        raise ErroMidia(f"{operacao}: {processo.stderr.strip()[-300:]}")
    return processo.stdout + processo.stderr


def ler_vui(caminho: Path) -> Fraction:
    saida = executar(
        ["ffmpeg", "-nostdin", "-v", "debug", "-i", str(caminho), "-map", "0:v:0", "-c", "copy",
         "-bsf:v", "trace_headers", "-frames:v", "1", "-f", "null", "-"],
        "ler VUI",
    )
    campos = dict((nome, int(valor)) for nome, valor in PADRAO_VUI.findall(saida))
    if {"num_units_in_tick", "time_scale"} - campos.keys():
        raise ErroMidia("ler VUI: timing ausente no SPS")
    return taxa_do_vui(campos["num_units_in_tick"], campos["time_scale"])


def ler_pts(caminho: Path) -> list[int]:
    saida = executar(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts",
         "-of", "csv=p=0", str(caminho)],
        "ler PTS",
    )
    valores = (linha.strip().rstrip(",") for linha in saida.splitlines())
    pts = [int(valor) for valor in valores if valor.lstrip("-").isdigit()]
    if len(pts) < 2:
        raise ErroMidia("ler PTS: menos de 2 pacotes de vídeo com PTS")
    return pts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arquivo", type=Path)
    parser.add_argument("taxa_esperada", type=Fraction, help="ex.: 60000/1001")
    parser.add_argument(
        "--tolerancia-ms", type=float, default=TOLERANCIA_TICKS * 1000 / TICKS_90KHZ,
        help="desvio máximo dos PTS; use 2 ms para destinos RTMP (FLV tem timestamps em ms)",
    )
    argumentos = parser.parse_args()
    try:
        taxa = ler_vui(argumentos.arquivo)
        cadencia = Cadencia(taxa, maior_desvio_ticks(ler_pts(argumentos.arquivo), taxa))
    except ErroMidia as error:
        print(f"erro: {error}", file=sys.stderr)
        return 2
    tolerancia_ticks = argumentos.tolerancia_ms * TICKS_90KHZ / 1000
    veredito = "OK" if cadencia.ok(argumentos.taxa_esperada, tolerancia_ticks) else "FALHA"
    print(f"Cadência: {veredito} (VUI {cadencia.taxa_vui}, maior desvio de PTS "
          f"{cadencia.maior_desvio_ticks:.1f} tick(s) de 90 kHz)")
    return 0 if veredito == "OK" else 1


if __name__ == "__main__":
    raise SystemExit(main())
