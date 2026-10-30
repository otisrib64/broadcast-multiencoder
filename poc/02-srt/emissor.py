#!/usr/bin/env python3
from __future__ import annotations

import argparse
import math
import signal
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Final, Literal

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstController", "1.0")
from gi.repository import GLib, Gst, GstController

CANAIS_DIR = Path(__file__).resolve().parents[1] / "01-sintetica"
sys.path.insert(0, str(CANAIS_DIR))
from canais import FREQUENCIAS_CANAIS_HZ, VOLUME_TOM_LINEAR  # noqa: E402
from compensacao import (  # noqa: E402
    ATRASO_AAC_PADRAO_AMOSTRAS,
    CompensacaoAac,
    amostras_nao_negativas,
    instalar_compensacao_aac,
)

Formato = Literal["p", "i"]

SAMPLES_PER_BUFFER: Final[int] = 480
BIP_FREQUENCIA_HZ: Final[float] = 3_000.0
BIP_DURACAO_NS: Final[int] = 40_000_000
FLASH_DURACAO_NS: Final[int] = 16_683_333
FILA_AUDIO_DURACAO_NS: Final[int] = 2_000_000_000
AUDIO_MONO_CAPS: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=1,"
    "channel-mask=(bitmask)0x0000000000000000"
)
FILA_AUDIO: Final[str] = (
    "queue max-size-buffers=0 max-size-bytes=0 "
    f"max-size-time={FILA_AUDIO_DURACAO_NS}"
)


@dataclass(frozen=True)
class Configuracao:
    destino: str
    duracao_segundos: float
    formato: Formato
    compensar_atraso_aac_amostras: int


@dataclass(frozen=True)
class Quantidades:
    quadros_entrada: int
    buffers_audio: int
    duracao_real_segundos: float


def numero_positivo(valor: str) -> float:
    try:
        numero = float(valor)
    except ValueError as error:
        raise argparse.ArgumentTypeError("deve ser um número") from error
    if not math.isfinite(numero) or numero <= 0:
        raise argparse.ArgumentTypeError("deve ser um número finito maior que zero")
    return numero


def criar_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Emissor SRT sintético de 16 canais")
    parser.add_argument(
        "--destino",
        required=True,
        help="HOST:PORT ou URI srt://HOST:PORT?mode=caller",
    )
    parser.add_argument("--duracao", type=numero_positivo, default=12.0)
    parser.add_argument("--formato", choices=("p", "i"), default="p")
    parser.add_argument(
        "--compensar-atraso-aac-amostras",
        type=amostras_nao_negativas,
        default=ATRASO_AAC_PADRAO_AMOSTRAS,
        help="priming do AAC a compensar; 0 desliga (padrão: 1024)",
    )
    return parser


def normalizar_destino(destino: str) -> str:
    if any(caractere.isspace() for caractere in destino):
        raise ValueError("--destino não pode conter espaços")
    uri = destino if destino.startswith("srt://") else f"srt://{destino}"
    if "?" not in uri:
        return f"{uri}?mode=caller"
    if "mode=" not in uri:
        return f"{uri}&mode=caller"
    if "mode=caller" not in uri:
        raise ValueError("--destino deve usar mode=caller")
    return uri


def ler_configuracao() -> Configuracao:
    argumentos = criar_parser().parse_args()
    formato: Formato = argumentos.formato
    return Configuracao(
        destino=normalizar_destino(argumentos.destino),
        duracao_segundos=argumentos.duracao,
        formato=formato,
        compensar_atraso_aac_amostras=argumentos.compensar_atraso_aac_amostras,
    )


def calcular_quantidades(configuracao: Configuracao) -> Quantidades:
    quadros = math.ceil(configuracao.duracao_segundos * 60_000 / 1_001)
    if configuracao.formato == "i" and quadros % 2 != 0:
        quadros += 1
    duracao_real = quadros * 1_001 / 60_000
    return Quantidades(quadros, math.ceil(duracao_real * 100), duracao_real)


def taxa_saida(formato: Formato) -> tuple[int, int]:
    return (60_000, 1_001) if formato == "p" else (30_000, 1_001)


def calcular_marcadores(configuracao: Configuracao, duracao_real: float) -> tuple[int, ...]:
    numerador, denominador = taxa_saida(configuracao.formato)
    marcadores: list[int] = []
    for segundo in range(1, math.ceil(duracao_real)):
        quadro = math.ceil(segundo * numerador / denominador)
        pts = Gst.util_uint64_scale(quadro, denominador * Gst.SECOND, numerador)
        if pts < round(duracao_real * Gst.SECOND):
            marcadores.append(pts)
    return tuple(marcadores)


def matriz_selecao_par(par: int) -> str:
    canais = (par * 2, par * 2 + 1)
    linhas = []
    for canal_selecionado in canais:
        valores = [
            "(float)1.0" if canal == canal_selecionado else "(float)0.0"
            for canal in range(16)
        ]
        linhas.append(f"<{','.join(valores)}>")
    return f"<{','.join(linhas)}>"


def descricao_video(configuracao: Configuracao, quantidades: Quantidades) -> str:
    caps_p = (
        "video/x-raw,format=I420,width=1920,height=1080,framerate=60000/1001,"
        "colorimetry=bt709,interlace-mode=progressive"
    )
    partes = [
        f"videotestsrc pattern=smpte is-live=true num-buffers={quantidades.quadros_entrada}",
        "videobalance name=flash brightness=0.0",
        caps_p,
        "timeoverlay",
    ]
    if configuracao.formato == "i":
        partes.extend(
            (
                "interlace field-pattern=1:1 top-field-first=true",
                "video/x-raw,format=I420,width=1920,height=1080,framerate=30000/1001,"
                "colorimetry=bt709,interlace-mode=interleaved,field-order=top-field-first",
            )
        )
    chave = 60 if configuracao.formato == "p" else 30
    entrelacado = " interlaced=true" if configuracao.formato == "i" else ""
    partes.extend(
        (
            "x264enc tune=zerolatency speed-preset=ultrafast threads=2 "
            f"bitrate=8000 key-int-max={chave}{entrelacado}",
            "h264parse config-interval=-1",
            "video/x-h264,stream-format=byte-stream,alignment=au",
            "queue name=fila_video_saida",
            "ts_mux.sink_256",
        )
    )
    return " ! ".join(partes)


def descricao_fonte_tom(indice: int, quantidades: Quantidades) -> str:
    destino = "audio_canal_1." if indice == 0 else f"queue name=canal_{indice + 1}"
    return (
        "audiotestsrc wave=sine is-live=true "
        f"freq={FREQUENCIAS_CANAIS_HZ[indice]} volume={VOLUME_TOM_LINEAR:.10f} "
        f"samplesperbuffer={SAMPLES_PER_BUFFER} num-buffers={quantidades.buffers_audio} "
        f"! {AUDIO_MONO_CAPS} ! {FILA_AUDIO} ! {destino}"
    )


def descricao_bip(quantidades: Quantidades) -> str:
    return (
        "audiotestsrc wave=sine is-live=true "
        f"freq={BIP_FREQUENCIA_HZ} volume=0.1 samplesperbuffer={SAMPLES_PER_BUFFER} "
        f"num-buffers={quantidades.buffers_audio} "
        f"! volume name=bip_vol volume=0.0 ! {AUDIO_MONO_CAPS} "
        f"! {FILA_AUDIO} ! audio_canal_1."
    )


def descricao_fontes_audio(quantidades: Quantidades) -> list[str]:
    mixer_canal_1 = (
        f"audiomixer name=audio_canal_1 ! {AUDIO_MONO_CAPS} "
        f"! {FILA_AUDIO} ! queue name=canal_1"
    )
    tons = [
        descricao_fonte_tom(indice, quantidades)
        for indice in range(len(FREQUENCIAS_CANAIS_HZ))
    ]
    return [mixer_canal_1, *tons, descricao_bip(quantidades)]


def descricao_saidas_audio() -> list[str]:
    caps = (
        "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,"
        "channel-mask=(bitmask)0x0000000000000003"
    )
    return [
        f"audio_tee. ! {FILA_AUDIO} ! audioconvert "
        f'mix-matrix="{matriz_selecao_par(par)}" ! {caps} '
        f"! avenc_aac bitrate=192000 ! identity name=compensacao_aac_{par} "
        f"! aacparse ! queue ! ts_mux.sink_{257 + par}"
        for par in range(8)
    ]


def criar_pipeline(configuracao: Configuracao, quantidades: Quantidades) -> Gst.Pipeline:
    caps_16 = (
        "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,"
        "channel-mask=(bitmask)0x0000000000000000"
    )
    partes = [
        "mpegtsmux name=ts_mux alignment=7 ! queue ! srtsink name=saida_srt sync=false",
        descricao_video(configuracao, quantidades),
        "interleave name=audio_16ch channel-positions-from-input=false "
        f"! {caps_16} ! tee name=audio_tee",
        *descricao_fontes_audio(quantidades),
        *descricao_saidas_audio(),
    ]
    pipeline = Gst.parse_launch(" ".join(partes))
    if not isinstance(pipeline, Gst.Pipeline):
        raise RuntimeError("GStreamer não criou um pipeline")
    saida = pipeline.get_by_name("saida_srt")
    if saida is None:
        raise RuntimeError("elemento srtsink ausente")
    saida.set_property("uri", configuracao.destino)
    ligar_canais_ao_interleave(pipeline)
    return pipeline


def ligar_canais_ao_interleave(pipeline: Gst.Pipeline) -> None:
    # O interleave numera os canais pela ordem em que os pads são pedidos, não pelo
    # nome sink_N; no parse_launch essa ordem varia. Pedir em ordem fixa 1..16.
    interleave = obter_elemento(pipeline, "audio_16ch")
    for canal in range(1, len(FREQUENCIAS_CANAIS_HZ) + 1):
        origem = obter_elemento(pipeline, f"canal_{canal}").get_static_pad("src")
        destino = interleave.request_pad_simple("sink_%u")
        if origem is None or destino is None:
            raise RuntimeError(f"pads do canal {canal} ausentes")
        if origem.link(destino) != Gst.PadLinkReturn.OK:
            raise RuntimeError(f"ligar canal {canal} ao interleave")


def obter_elemento(pipeline: Gst.Pipeline, nome: str) -> Gst.Element:
    elemento = pipeline.get_by_name(nome)
    if elemento is None:
        raise RuntimeError(f"elemento {nome} ausente")
    return elemento


def compensar_atraso_aac(
    pipeline: Gst.Pipeline,
    amostras: int,
) -> CompensacaoAac:
    compensacoes = [
        instalar_compensacao_aac(obter_elemento(pipeline, f"compensacao_aac_{par}"), amostras)
        for par in range(8)
    ]
    return compensacoes[0]


def controlar_degrau(
    elemento: Gst.Element,
    propriedade: str,
    marcadores_ns: tuple[int, ...],
    duracao_ns: int,
) -> None:
    controle = GstController.InterpolationControlSource.new()
    controle.set_property("mode", GstController.InterpolationMode.NONE)
    pontos = [(0, 0.0)]
    for marcador in marcadores_ns:
        pontos.extend(((marcador, 1.0), (marcador + duracao_ns, 0.0)))
    for instante, valor in pontos:
        if not controle.set(instante, valor):
            raise RuntimeError(f"programar {propriedade} no PTS {instante}")
    binding = GstController.DirectControlBinding.new_absolute(
        elemento,
        propriedade,
        controle,
    )
    if binding is None or not elemento.add_control_binding(binding):
        raise RuntimeError(f"vincular controle absoluto de {propriedade}")


def duracao_flash_ns(formato: Formato) -> int:
    # Em 1080i o flash cobre os dois campos de um quadro; com 1 frame de 59,94p ele
    # viraria um único campo e não seria detectado na saída entrelaçada.
    return FLASH_DURACAO_NS * (2 if formato == "i" else 1)


def programar_marcadores(
    pipeline: Gst.Pipeline,
    marcadores_ns: tuple[int, ...],
    formato: Formato,
) -> None:
    # Fontes is-live usam running-time e segmentos iniciados em zero. Portanto,
    # seus PTS têm a mesma origem do stream-time consumido pelos controllers.
    flash = obter_elemento(pipeline, "flash")
    bip = obter_elemento(pipeline, "bip_vol")
    controlar_degrau(flash, "brightness", marcadores_ns, duracao_flash_ns(formato))
    controlar_degrau(bip, "volume", marcadores_ns, BIP_DURACAO_NS)


def logar_marcadores(marcadores_ns: tuple[int, ...]) -> None:
    for indice, pts in enumerate(marcadores_ns, start=1):
        print(
            f"marcador {indice}: pts={pts} ns ({pts / Gst.SECOND:.6f} s), "
            f"flash={FLASH_DURACAO_NS} ns, bip={BIP_DURACAO_NS} ns",
            file=sys.stderr,
            flush=True,
        )


def executar_pipeline(pipeline: Gst.Pipeline) -> int:
    loop = GLib.MainLoop()
    resultado = {"codigo": 0}

    def receber_mensagem(_bus: Gst.Bus, mensagem: Gst.Message) -> None:
        if mensagem.type == Gst.MessageType.ERROR:
            erro, detalhe = mensagem.parse_error()
            print(
                f"erro: pipeline: {erro}; debug={detalhe or 'indisponível'}",
                file=sys.stderr,
            )
            resultado["codigo"] = 1
            loop.quit()
        elif mensagem.type == Gst.MessageType.EOS:
            loop.quit()

    def encerrar(_sinal: int, _frame: object) -> None:
        GLib.idle_add(pipeline.send_event, Gst.Event.new_eos())

    bus = pipeline.get_bus()
    bus.add_signal_watch()
    bus.connect("message", receber_mensagem)
    signal.signal(signal.SIGINT, encerrar)
    signal.signal(signal.SIGTERM, encerrar)
    if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
        raise RuntimeError("pipeline recusou o estado PLAYING")
    try:
        loop.run()
    finally:
        pipeline.set_state(Gst.State.NULL)
        bus.remove_signal_watch()
    return resultado["codigo"]


def main() -> int:
    Gst.init(None)
    try:
        configuracao = ler_configuracao()
        quantidades = calcular_quantidades(configuracao)
        marcadores = calcular_marcadores(configuracao, quantidades.duracao_real_segundos)
        pipeline = criar_pipeline(configuracao, quantidades)
        compensacao = compensar_atraso_aac(
            pipeline,
            configuracao.compensar_atraso_aac_amostras,
        )
        programar_marcadores(pipeline, marcadores, configuracao.formato)
        logar_marcadores(marcadores)
        print(
            f"emissor: {configuracao.formato=} destino={configuracao.destino} "
            f"duração={quantidades.duracao_real_segundos:.3f}s marcadores={len(marcadores)} "
            f"atraso_aac_amostras={compensacao.amostras} "
            f"atraso_aac_ns={compensacao.atraso_ns}",
            flush=True,
        )
        return executar_pipeline(pipeline)
    except (GLib.Error, RuntimeError, ValueError) as error:
        print(f"erro: configurar emissor: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
