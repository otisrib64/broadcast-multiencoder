from __future__ import annotations

import argparse
from dataclasses import dataclass
from typing import Final, Protocol

TAXA_AUDIO_HZ: Final[int] = 48_000
NANOSSEGUNDOS_POR_SEGUNDO: Final[int] = 1_000_000_000
# 0 por padrão: compensar via Pad.set_offset no vídeo foi medido e rejeitado (29/10),
# o mux passou a variar o sync entre rodadas. Ver docs/plano.md.
ATRASO_AAC_PADRAO_AMOSTRAS: Final[int] = 0


class PadComOffset(Protocol):
    def set_offset(self, offset: int) -> None: ...


@dataclass(frozen=True)
class CompensacaoAac:
    amostras: int
    taxa_audio_hz: int
    offset_video_ns: int

    @property
    def habilitada(self) -> bool:
        return self.amostras > 0


def amostras_nao_negativas(valor: str) -> int:
    try:
        amostras = int(valor)
    except ValueError as error:
        raise argparse.ArgumentTypeError("deve ser um inteiro") from error
    if amostras < 0:
        raise argparse.ArgumentTypeError("deve ser maior ou igual a zero")
    return amostras


def calcular_atraso_ns(amostras: int, taxa_audio_hz: int = TAXA_AUDIO_HZ) -> int:
    if amostras < 0:
        raise ValueError("amostras deve ser maior ou igual a zero")
    if taxa_audio_hz <= 0:
        raise ValueError("taxa_audio_hz deve ser maior que zero")
    numerador = amostras * NANOSSEGUNDOS_POR_SEGUNDO
    return (numerador + taxa_audio_hz // 2) // taxa_audio_hz


def aplicar_compensacao_no_video(
    pad_video_saida: PadComOffset,
    amostras: int,
) -> CompensacaoAac:
    """Atrasa o running-time do vídeo para compensar o priming do AAC.

    Gst.Pad.set_offset é confiável em pads de saída. O offset positivo no vídeo é
    equivalente ao offset negativo no áudio, sem criar timestamps negativos no
    início do stream.
    """
    offset_ns = calcular_atraso_ns(amostras)
    pad_video_saida.set_offset(offset_ns)
    return CompensacaoAac(amostras, TAXA_AUDIO_HZ, offset_ns)
