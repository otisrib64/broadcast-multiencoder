from __future__ import annotations

import pytest

from compensacao import calcular_atraso_ns, pts_compensado


def test_calcula_priming_padrao_em_nanossegundos() -> None:
    assert calcular_atraso_ns(1_024) == 21_333_333


@pytest.mark.parametrize(
    ("pts_ns", "esperado"),
    [(0, None), (21_333_332, None), (21_333_333, 0), (42_666_666, 21_333_333)],
)
def test_adianta_pts_e_descarta_pacotes_so_de_priming(pts_ns: int, esperado: int | None) -> None:
    assert pts_compensado(pts_ns, 21_333_333) == esperado


def test_rejeita_quantidade_negativa() -> None:
    with pytest.raises(ValueError, match="maior ou igual a zero"):
        calcular_atraso_ns(-1)
