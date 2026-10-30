from __future__ import annotations

from dataclasses import dataclass

import numpy as np
import pytest

from analisar_canais import (
    AmostrasFaixa,
    CanalEsperado,
    ContribuicaoEsperada,
    Expected,
    FaixaEsperada,
    Problema,
    analisar_amostras,
)

SAMPLE_RATE = 48_000
DURACAO_SECONDS = 1.5
FREQ_CANAL_1 = 211
FREQ_CANAL_2 = 307

Tom = tuple[int, float]
Sinais = tuple[tuple[Tom, ...], ...]


@dataclass(frozen=True)
class Cenario:
    sinais: Sinais
    problemas: tuple[tuple[Problema, ...], ...]


def criar_expected() -> Expected:
    canais = (
        CanalEsperado("1", (ContribuicaoEsperada(FREQ_CANAL_1, -20.0),)),
        CanalEsperado("2", (ContribuicaoEsperada(FREQ_CANAL_2, -20.0),)),
    )
    return Expected((FaixaEsperada(0, canais),))


def sintetizar_canal(tons: tuple[Tom, ...]) -> np.ndarray:
    instantes = np.arange(round(SAMPLE_RATE * DURACAO_SECONDS), dtype=np.float64) / SAMPLE_RATE
    sinal = sum(
        np.power(10.0, nivel_dbfs / 20.0) * np.sin(2.0 * np.pi * frequencia * instantes)
        for frequencia, nivel_dbfs in tons
    )
    if isinstance(sinal, int):
        return np.zeros(instantes.size, dtype=np.float32)
    return sinal.astype(np.float32)


def criar_amostras(sinais: Sinais, codec: str = "pcm_s24le") -> AmostrasFaixa:
    canais = tuple(sintetizar_canal(tons) for tons in sinais)
    return AmostrasFaixa(0, codec, SAMPLE_RATE, np.column_stack(canais))


CENARIOS = (
    pytest.param(
        Cenario(
            sinais=(((FREQ_CANAL_1, -20.0),), ((FREQ_CANAL_2, -20.0),)),
            problemas=((), ()),
        ),
        id="aceita-canal-correto",
    ),
    pytest.param(
        Cenario(
            sinais=(((FREQ_CANAL_2, -20.0),), ((FREQ_CANAL_1, -20.0),)),
            problemas=(("troca",), ("troca",)),
        ),
        id="detecta-troca-de-canais",
    ),
    pytest.param(
        Cenario(
            sinais=(
                ((FREQ_CANAL_1, -20.0), (FREQ_CANAL_2, -20.0)),
                ((FREQ_CANAL_2, -20.0),),
            ),
            problemas=(("soma indevida",), ()),
        ),
        id="detecta-soma-indevida",
    ),
    pytest.param(
        Cenario(
            sinais=((), ((FREQ_CANAL_2, -20.0),)),
            problemas=(("perda",), ()),
        ),
        id="detecta-perda",
    ),
    pytest.param(
        Cenario(
            sinais=(((FREQ_CANAL_1, -23.0),), ((FREQ_CANAL_2, -20.0),)),
            problemas=(("ganho fora",), ()),
        ),
        id="detecta-ganho-fora",
    ),
    pytest.param(
        Cenario(
            sinais=(
                ((FREQ_CANAL_1, -20.0), (FREQ_CANAL_2, -50.0)),
                ((FREQ_CANAL_2, -20.0),),
            ),
            problemas=(("soma indevida",), ()),
        ),
        id="rejeita-vazamento-de-menos-50-dbfs",
    ),
    pytest.param(
        Cenario(
            sinais=(
                ((FREQ_CANAL_1, -20.0), (FREQ_CANAL_2, -70.0)),
                ((FREQ_CANAL_2, -20.0),),
            ),
            problemas=((), ()),
        ),
        id="aceita-vazamento-de-menos-70-dbfs",
    ),
)


@pytest.mark.parametrize("cenario", CENARIOS)
def test_classifica_cenarios_de_canal(cenario: Cenario) -> None:
    resultados = analisar_amostras((criar_amostras(cenario.sinais),), criar_expected())
    assert tuple(resultado.problemas for resultado in resultados) == cenario.problemas


def test_aplica_tolerancia_padrao_do_aac() -> None:
    sinais = (((FREQ_CANAL_1, -20.7),), ((FREQ_CANAL_2, -20.0),))
    resultados = analisar_amostras((criar_amostras(sinais, codec="aac"),), criar_expected())
    assert all(resultado.ok for resultado in resultados)

