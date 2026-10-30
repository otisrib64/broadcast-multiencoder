from __future__ import annotations

import pytest

from comparar_video import fracao_comum


@pytest.mark.parametrize(
    ("conjuntos", "esperada"),
    [
        ([{"a", "b", "c"}, {"a", "b", "c"}], 1.0),
        ([{"a", "b"}, {"z", "a", "b"}, {"a", "b", "y"}], 1.0),
        ([{"a", "b", "c", "d"}, {"a", "b", "x", "y"}], 0.5),
        ([set(), {"a"}], 0.0),
    ],
)
def test_mede_fracao_de_pacotes_comuns_ao_menor_destino(conjuntos: list[set[str]], esperada: float) -> None:
    assert fracao_comum(conjuntos) == esperada
