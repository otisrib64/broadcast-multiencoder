from __future__ import annotations

import pytest

from medir_sync import parear_eventos


@pytest.mark.parametrize(
    ("flashes", "bips", "periodo_frame_ms", "esperado"),
    (
        ((1.0, 2.0), (1.0, 2.0), 16.683, True),
        ((1.0, 2.0), (1.010, 2.010), 16.683, True),
        ((1.0, 2.0), (0.975, 1.975), 16.683, False),
        ((1.0,), (), 16.683, False),
    ),
    ids=("offset-zero", "offset-mais-10-ms", "offset-menos-25-ms", "flash-sem-bip"),
)
def test_classifica_offsets_por_periodo_de_frame(
    flashes: tuple[float, ...],
    bips: tuple[float, ...],
    periodo_frame_ms: float,
    esperado: bool,
) -> None:
    resultado = parear_eventos(flashes, bips, periodo_frame_ms)

    assert resultado.ok is esperado
