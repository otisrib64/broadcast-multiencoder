#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
from typing import Final, Literal

FREQUENCIAS_CANAIS_HZ: Final[tuple[int, ...]] = (
    211,
    307,
    401,
    503,
    601,
    701,
    809,
    907,
    1009,
    1103,
    1201,
    1301,
    1409,
    1511,
    1601,
    1709,
)
NIVEL_TOM_DBFS: Final[float] = -20.0
VOLUME_TOM_LINEAR: Final[float] = math.pow(10.0, NIVEL_TOM_DBFS / 20.0)

TipoExpected = Literal["ref", "ts"]


def criar_canal(numero: int) -> dict[str, object]:
    frequencia = FREQUENCIAS_CANAIS_HZ[numero - 1]
    return {
        "nome": str(numero),
        "contribuicoes": [
            {"freq_hz": frequencia, "ganho_db": NIVEL_TOM_DBFS},
        ],
    }


def criar_expected(tipo: TipoExpected) -> dict[str, object]:
    if tipo == "ref":
        faixas = [{"indice": 0, "canais": [criar_canal(i) for i in range(1, 17)]}]
        return {"faixas": faixas}

    faixas = [
        {
            "indice": indice,
            "canais": [criar_canal(2 * indice + 1), criar_canal(2 * indice + 2)],
        }
        for indice in range(8)
    ]
    return {"faixas": faixas}


def gravar_expected(caminho: Path, tipo: TipoExpected) -> None:
    caminho.parent.mkdir(parents=True, exist_ok=True)
    conteudo = json.dumps(criar_expected(tipo), ensure_ascii=False, indent=2)
    caminho.write_text(f"{conteudo}\n", encoding="utf-8")


def criar_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Identidade dos 16 canais da PoC 01")
    grupo = parser.add_mutually_exclusive_group(required=True)
    grupo.add_argument(
        "--listar-gst",
        action="store_true",
        help="imprime frequência e volume linear para o pipeline GStreamer",
    )
    grupo.add_argument("--gerar", choices=("ref", "ts"), help="gera um expected.json")
    parser.add_argument("--saida", type=Path, help="destino usado com --gerar")
    return parser


def main() -> int:
    argumentos = criar_parser().parse_args()
    if argumentos.listar_gst:
        for frequencia in FREQUENCIAS_CANAIS_HZ:
            print(f"{frequencia} {VOLUME_TOM_LINEAR:.10f}")
        return 0

    if argumentos.saida is None:
        raise SystemExit("--saida é obrigatório com --gerar")

    gravar_expected(argumentos.saida, argumentos.gerar)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

