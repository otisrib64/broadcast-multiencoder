from __future__ import annotations

from fractions import Fraction

import pytest

from verificar_cadencia import Cadencia, maior_desvio_ticks, taxa_do_vui

NTSC_60P = Fraction(60000, 1001)


@pytest.mark.parametrize(
    ("num_units", "time_scale", "esperada"),
    [(1001, 120000, Fraction(60000, 1001)), (1001, 60000, Fraction(30000, 1001)), (1, 120, Fraction(60))],
)
def test_converte_timing_do_vui_em_taxa(num_units: int, time_scale: int, esperada: Fraction) -> None:
    assert taxa_do_vui(num_units, time_scale) == esperada


@pytest.mark.parametrize(
    ("pts", "aprova"),
    [
        ([0, 1501, 3003, 4504, 6006], True),
        ([0, 1501, 3003, 4503, 6006], True),
        ([0, 1501, 3003, 4480, 6006], True),
        ([0, 1501, 3003, 4400, 6006], False),
        ([0, 1501, 3003, 6006], False),
        ([2**33 - 3003, 2**33 - 1502, 0, 1501, 3003], True),
    ],
)
def test_avalia_jitter_dos_pts(pts: list[int], aprova: bool) -> None:
    assert Cadencia(NTSC_60P, maior_desvio_ticks(pts, NTSC_60P)).ok(NTSC_60P) is aprova


def test_reprova_vui_com_taxa_diferente() -> None:
    assert Cadencia(Fraction(60), 0.0).ok(NTSC_60P) is False
