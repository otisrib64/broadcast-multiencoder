from __future__ import annotations

import argparse
from dataclasses import dataclass
from typing import TYPE_CHECKING, Final

if TYPE_CHECKING:
    from gi.repository import Gst

TAXA_AUDIO_HZ: Final[int] = 48_000
NANOSSEGUNDOS_POR_SEGUNDO: Final[int] = 1_000_000_000
# 1024 = priming do avenc_aac, validado em 29/10 (sync +1,7 a 2,7 ms em 3/3 rodadas). Histórico:
# Pad.set_offset no vídeo foi rejeitado (sync instável); ver docs/plano.md.
ATRASO_AAC_PADRAO_AMOSTRAS: Final[int] = 1_024


@dataclass(frozen=True)
class CompensacaoAac:
    amostras: int
    taxa_audio_hz: int
    atraso_ns: int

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



def pts_compensado(pts_ns: int, atraso_ns: int) -> int | None:
    """PTS do pacote AAC sem o priming; None quando o pacote só contém priming."""
    if pts_ns < atraso_ns:
        return None
    return pts_ns - atraso_ns


def instalar_compensacao_aac(identidade: "Gst.Element", amostras: int) -> CompensacaoAac:
    """Adianta o PTS dos pacotes AAC pelo priming do encoder.

    `identidade` é um `identity signal-handoffs=true` logo após o avenc_aac. No
    gst-python 1.26 o buffer é imutável em pad probes, mas gravável no handoff;
    o probe (só leitura) descarta os pacotes de priming antes do identity.
    """
    from gi.repository import Gst

    compensacao = CompensacaoAac(amostras, TAXA_AUDIO_HZ, calcular_atraso_ns(amostras))
    if not compensacao.habilitada:
        return compensacao

    def descartar_priming(_pad: Gst.Pad, info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
        buffer = info.get_buffer()
        if buffer is None or pts_compensado(buffer.pts, compensacao.atraso_ns) is None:
            return Gst.PadProbeReturn.DROP
        return Gst.PadProbeReturn.OK

    def adiantar_pts(_elemento: Gst.Element, buffer: Gst.Buffer) -> None:
        novo_pts = pts_compensado(buffer.pts, compensacao.atraso_ns)
        if novo_pts is not None:
            buffer.pts = novo_pts
            buffer.dts = novo_pts

    pad_entrada = identidade.get_static_pad("sink")
    if pad_entrada is None:
        raise RuntimeError(f"{identidade.name}: pad sink ausente")
    pad_entrada.add_probe(Gst.PadProbeType.BUFFER, descartar_priming)
    identidade.set_property("signal-handoffs", True)
    identidade.connect("handoff", adiantar_pts)
    return compensacao
