from __future__ import annotations

import pytest

from compensacao import aplicar_compensacao_no_video, calcular_atraso_ns


class PadFalso:
    def __init__(self) -> None:
        self.offset: int | None = None

    def set_offset(self, offset: int) -> None:
        self.offset = offset


def test_calcula_priming_padrao_em_nanossegundos() -> None:
    assert calcular_atraso_ns(1_024) == 21_333_333


def test_desliga_compensacao_com_zero_amostras() -> None:
    pad = PadFalso()

    compensacao = aplicar_compensacao_no_video(pad, 0)

    assert compensacao.habilitada is False
    assert pad.offset == 0


def test_rejeita_quantidade_negativa() -> None:
    with pytest.raises(ValueError, match="maior ou igual a zero"):
        calcular_atraso_ns(-1)
