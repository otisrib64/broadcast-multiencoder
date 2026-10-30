from __future__ import annotations

import pytest

gi = pytest.importorskip("gi")

from destino import proximo_backoff_s  # noqa: E402


@pytest.mark.parametrize(
    ("tentativa", "sorteio", "esperado"),
    [
        (1, 0.5, 1.0),
        (2, 0.5, 2.0),
        (3, 0.5, 4.0),
        (6, 0.5, 30.0),
        (20, 0.5, 30.0),
        (1, 0.0, 0.8),
        (1, 1.0, 1.2),
    ],
)
def test_calcula_espera_exponencial_com_teto_e_jitter(tentativa: int, sorteio: float, esperado: float) -> None:
    assert proximo_backoff_s(tentativa, sorteio) == pytest.approx(esperado)
