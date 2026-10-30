#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import re
import signal
import sys
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Final, Literal, cast

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, GObject, Gst

from compensacao import (
    ATRASO_AAC_PADRAO_AMOSTRAS,
    CompensacaoAac,
    amostras_nao_negativas,
    instalar_compensacao_aac,
)

Formato = Literal["p", "i"]
BackendMatriz = Literal["audiomixmatrix", "audioconvert"]
ApiMatriz = Literal["Gst.ValueArray", "GObject.Value"]

PID_VIDEO: Final[int] = 0x100
PID_PAD_RE: Final[re.Pattern[str]] = re.compile(r"_([0-9a-fA-F]{4,})$")
CAPS_AUDIO_16: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=16,"
    "channel-mask=(bitmask)0x0000000000000000"
)
CAPS_AUDIO_2: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2,"
    "channel-mask=(bitmask)0x0000000000000003"
)
PRIMEIROS_PTS_A_LOGAR: Final[int] = 5
TOLERANCIA_PTS_NS: Final[int] = 1_000_000


class ErroConfiguracao(Exception):
    pass


@dataclass(frozen=True)
class EntradaMapa:
    pid: int
    canal_origem: int
    para: int


@dataclass(frozen=True)
class Configuracao:
    porta: int
    formato: Formato
    mapa: Path
    saida: Path
    saida_srt: str | None
    timeout_pid_segundos: float
    encerrar_sem_entrada_ms: int
    programa: str
    compensar_atraso_aac_amostras: int


@dataclass
class EstadoPts:
    etapa: str
    quadros: int = 0
    pts_anterior_ns: int | None = None


class LoggerJson:
    def __init__(self, programa: str) -> None:
        self.programa = programa

    def emitir(self, level: str, operation: str, **campos: object) -> None:
        evento: dict[str, object] = {
            "ts": datetime.now(timezone.utc).isoformat(timespec="milliseconds"),
            "level": level,
            "operation": operation,
            "programa": self.programa,
            **campos,
        }
        print(json.dumps(evento, ensure_ascii=False, separators=(",", ":")), flush=True)


def exigir_objeto(valor: object, contexto: str) -> Mapping[str, object]:
    if not isinstance(valor, dict):
        raise ErroConfiguracao(f"{contexto}: esperado objeto JSON")
    return cast(Mapping[str, object], valor)


def exigir_lista(valor: object, contexto: str) -> Sequence[object]:
    if not isinstance(valor, list):
        raise ErroConfiguracao(f"{contexto}: esperada lista JSON")
    return cast(Sequence[object], valor)


def exigir_inteiro(valor: object, contexto: str) -> int:
    if isinstance(valor, bool) or not isinstance(valor, int):
        raise ErroConfiguracao(f"{contexto}: esperado inteiro")
    return valor


def parsear_pid(valor: object, contexto: str) -> int:
    if isinstance(valor, int) and not isinstance(valor, bool):
        pid = valor
    elif isinstance(valor, str):
        try:
            pid = int(valor, 0)
        except ValueError as error:
            raise ErroConfiguracao(f"{contexto}: PID inválido: {valor}") from error
    else:
        raise ErroConfiguracao(f"{contexto}: esperado inteiro ou texto hexadecimal")
    if pid <= 0 or pid > 0x1FFF:
        raise ErroConfiguracao(f"{contexto}: PID fora do intervalo MPEG-TS")
    return pid


def parsear_entrada(valor: object, indice: int) -> EntradaMapa:
    contexto = f"mapa[{indice}]"
    objeto = exigir_objeto(valor, contexto)
    campos = ("pid", "canal_origem", "para")
    ausentes = [campo for campo in campos if campo not in objeto]
    if ausentes:
        raise ErroConfiguracao(f"{contexto}: campos ausentes: {', '.join(ausentes)}")
    entrada = EntradaMapa(
        parsear_pid(objeto["pid"], f"{contexto}.pid"),
        exigir_inteiro(objeto["canal_origem"], f"{contexto}.canal_origem"),
        exigir_inteiro(objeto["para"], f"{contexto}.para"),
    )
    if entrada.canal_origem not in (0, 1):
        raise ErroConfiguracao(f"{contexto}.canal_origem: esperado 0 ou 1")
    if entrada.para not in range(1, 17):
        raise ErroConfiguracao(f"{contexto}.para: esperado valor de 1 a 16")
    return entrada


def validar_mapa(entradas: Sequence[EntradaMapa]) -> None:
    origens = {(entrada.pid, entrada.canal_origem) for entrada in entradas}
    destinos = {entrada.para for entrada in entradas}
    if len(entradas) != 16:
        raise ErroConfiguracao(f"mapa: esperadas 16 entradas, encontradas {len(entradas)}")
    if len(origens) != len(entradas):
        raise ErroConfiguracao("mapa: combinação PID/canal_origem duplicada")
    if destinos != set(range(1, 17)):
        raise ErroConfiguracao("mapa: destinos devem cobrir exatamente os canais 1..16")
    canais_por_pid: dict[int, set[int]] = {}
    for entrada in entradas:
        canais_por_pid.setdefault(entrada.pid, set()).add(entrada.canal_origem)
    incompletos = [pid for pid, canais in canais_por_pid.items() if canais != {0, 1}]
    if incompletos:
        texto = ", ".join(f"0x{pid:03x}" for pid in sorted(incompletos))
        raise ErroConfiguracao(f"mapa: PIDs sem os canais de origem 0 e 1: {texto}")


def carregar_mapa(caminho: Path) -> tuple[EntradaMapa, ...]:
    try:
        valor: object = json.loads(caminho.read_text(encoding="utf-8"))
    except OSError as error:
        raise ErroConfiguracao(f"ler mapa {caminho}: {error}") from error
    except json.JSONDecodeError as error:
        raise ErroConfiguracao(f"parsear mapa {caminho}: {error}") from error
    entradas = tuple(
        parsear_entrada(item, indice)
        for indice, item in enumerate(exigir_lista(valor, "mapa"))
    )
    validar_mapa(entradas)
    return entradas


def inteiro_positivo(valor: str) -> int:
    try:
        numero = int(valor)
    except ValueError as error:
        raise argparse.ArgumentTypeError("deve ser um inteiro") from error
    if numero <= 0:
        raise argparse.ArgumentTypeError("deve ser maior que zero")
    return numero


def numero_positivo(valor: str) -> float:
    try:
        numero = float(valor)
    except ValueError as error:
        raise argparse.ArgumentTypeError("deve ser um número") from error
    if not math.isfinite(numero) or numero <= 0:
        raise argparse.ArgumentTypeError("deve ser um número finito maior que zero")
    return numero


def criar_parser() -> argparse.ArgumentParser:
    diretorio = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description="Motor PoC SRT com 16 canais discretos")
    parser.add_argument("--porta", type=inteiro_positivo, default=9000)
    parser.add_argument("--formato", choices=("p", "i"), default="p")
    parser.add_argument("--mapa", type=Path, default=diretorio / "mapa_entrada.json")
    parser.add_argument("--saida", type=Path)
    parser.add_argument("--saida-srt")
    parser.add_argument("--timeout-pid-segundos", type=numero_positivo, default=5.0)
    parser.add_argument("--encerrar-sem-entrada-ms", type=inteiro_positivo, default=3000)
    parser.add_argument("--programa", default="etapa4")
    parser.add_argument(
        "--compensar-atraso-aac-amostras",
        type=amostras_nao_negativas,
        default=ATRASO_AAC_PADRAO_AMOSTRAS,
        help="priming do AAC a compensar; 0 desliga (padrão: 1024)",
    )
    return parser


def normalizar_saida_srt(valor: str | None) -> str | None:
    if valor is None:
        return None
    if any(caractere.isspace() for caractere in valor):
        raise ErroConfiguracao("--saida-srt não pode conter espaços")
    uri = valor if valor.startswith("srt://") else f"srt://{valor}"
    separador = "&" if "?" in uri else "?"
    return uri if "mode=" in uri else f"{uri}{separador}mode=caller"


def ler_configuracao() -> Configuracao:
    argumentos = criar_parser().parse_args()
    formato: Formato = argumentos.formato
    saida = argumentos.saida or Path(f"out/etapa4_{formato}.ts")
    if argumentos.porta > 65_535:
        raise ErroConfiguracao("--porta deve ser menor ou igual a 65535")
    if not argumentos.programa:
        raise ErroConfiguracao("--programa não pode ser vazio")
    return Configuracao(
        porta=argumentos.porta,
        formato=formato,
        mapa=argumentos.mapa,
        saida=saida,
        saida_srt=normalizar_saida_srt(argumentos.saida_srt),
        timeout_pid_segundos=argumentos.timeout_pid_segundos,
        encerrar_sem_entrada_ms=argumentos.encerrar_sem_entrada_ms,
        programa=argumentos.programa,
        compensar_atraso_aac_amostras=argumentos.compensar_atraso_aac_amostras,
    )


def criar_elemento(fabrica: str, nome: str) -> Gst.Element:
    elemento = Gst.ElementFactory.make(fabrica, nome)
    if elemento is None:
        raise ErroConfiguracao(f"criar elemento {nome}: fábrica {fabrica} indisponível")
    return elemento


def exigir_pad_estatico(elemento: Gst.Element, nome: str) -> Gst.Pad:
    pad = elemento.get_static_pad(nome)
    if pad is None:
        raise ErroConfiguracao(f"elemento {elemento.name}: pad estático {nome} ausente")
    return pad


def solicitar_pad(elemento: Gst.Element, nome: str) -> Gst.Pad:
    pad = elemento.request_pad_simple(nome)
    if pad is None:
        raise ErroConfiguracao(f"elemento {elemento.name}: não criou o pad {nome}")
    return pad


def ligar_elementos(*elementos: Gst.Element) -> None:
    for origem, destino in zip(elementos, elementos[1:]):
        if not origem.link(destino):
            raise ErroConfiguracao(f"ligar {origem.name} -> {destino.name}")


def ligar_pad(origem: Gst.Pad, destino: Gst.Pad, contexto: str) -> None:
    resultado = origem.link(destino)
    if resultado != Gst.PadLinkReturn.OK:
        raise ErroConfiguracao(f"{contexto}: resultado {resultado.value_nick}")


def matriz_par(par: int) -> tuple[tuple[float, ...], tuple[float, ...]]:
    esquerdo = par * 2
    direito = esquerdo + 1
    return tuple(
        tuple(1.0 if canal == selecionado else 0.0 for canal in range(16))
        for selecionado in (esquerdo, direito)
    )


def criar_gvalue_matriz(elemento: Gst.Element, matriz: Sequence[Sequence[float]]) -> GObject.Value:
    propriedade = elemento.find_property("matrix")
    if propriedade is None:
        raise ValueError("propriedade matrix ausente")
    valor_matriz = GObject.Value()
    valor_matriz.init(propriedade.value_type)
    for linha in matriz:
        valor_linha = GObject.Value()
        valor_linha.init(propriedade.value_type)
        for coeficiente in linha:
            valor_coeficiente = GObject.Value()
            valor_coeficiente.init(GObject.TYPE_DOUBLE)
            valor_coeficiente.set_double(coeficiente)
            Gst.ValueArray.append_value(valor_linha, valor_coeficiente)
        Gst.ValueArray.append_value(valor_matriz, valor_linha)
    return valor_matriz


def criar_gst_value_array(matriz: Sequence[Sequence[float]]) -> object:
    linhas = [Gst.ValueArray(tuple(linha)) for linha in matriz]
    return Gst.ValueArray(linhas)


def tamanho_value_array(valor: object) -> int:
    try:
        return len(cast(Sequence[object], valor))
    except TypeError:
        return Gst.ValueArray.get_size(valor)


def configurar_audiomixmatrix(
    elemento: Gst.Element,
    matriz: Sequence[Sequence[float]],
) -> ApiMatriz:
    elemento.set_property("in-channels", 16)
    elemento.set_property("out-channels", 2)
    elemento.set_property("channel-mask", 3)
    api: ApiMatriz = "Gst.ValueArray"
    try:
        elemento.set_property("matrix", criar_gst_value_array(matriz))
    except (AttributeError, TypeError, ValueError):
        api = "GObject.Value"
        elemento.set_property("matrix", criar_gvalue_matriz(elemento, matriz))
    recebido = elemento.get_property("matrix")
    if tamanho_value_array(recebido) != 2:
        raise ValueError("audiomixmatrix não reteve as duas linhas da matriz")
    return api


def escolher_backend_matriz(logger: LoggerJson) -> BackendMatriz:
    elemento = criar_elemento("audiomixmatrix", "teste_matriz")
    try:
        api = configurar_audiomixmatrix(elemento, matriz_par(0))
    except (AttributeError, TypeError, ValueError, GLib.Error) as error:
        logger.emitir(
            "WARN",
            "matrix_backend",
            backend="audioconvert",
            motivo=f"API audiomixmatrix rejeitada: {error}",
        )
        return "audioconvert"
    logger.emitir("INFO", "matrix_backend", backend="audiomixmatrix", api=api)
    return "audiomixmatrix"


def serializar_matriz(matriz: Sequence[Sequence[float]]) -> str:
    linhas = []
    for linha in matriz:
        valores = ",".join(f"(float){coeficiente:.1f}" for coeficiente in linha)
        linhas.append(f"<{valores}>")
    return f"<{','.join(linhas)}>"


def descricao_encoder_video(formato: Formato) -> str:
    chave = 60 if formato == "p" else 30
    entrelacado = " interlaced=true" if formato == "i" else ""
    return (
        "x264enc name=encoder_video tune=zerolatency speed-preset=ultrafast "
        f"threads=2 bitrate=8000 key-int-max={chave} insert-vui=true{entrelacado}"
    )


def caps_video_encoder(formato: Formato) -> str:
    comum = "video/x-raw,format=I420,width=1920,height=1080,colorimetry=bt709"
    if formato == "p":
        return f"{comum},framerate=60000/1001,interlace-mode=progressive"
    return (
        f"{comum},framerate=30000/1001,interlace-mode=interleaved,"
        "field-order=top-field-first"
    )


def periodo_frame_ns(formato: Formato) -> int:
    taxa = 60_000 if formato == "p" else 30_000
    return Gst.util_uint64_scale(Gst.SECOND, 1_001, taxa)


class Motor:
    def __init__(self, configuracao: Configuracao, mapa: tuple[EntradaMapa, ...]) -> None:
        self.configuracao = configuracao
        self.mapa = mapa
        self.logger = LoggerJson(configuracao.programa)
        self.backend_matriz = escolher_backend_matriz(self.logger)
        self.pipeline = Gst.Pipeline.new("motor_etapa4")
        if self.pipeline is None:
            raise ErroConfiguracao("criar pipeline do motor")
        self.loop = GLib.MainLoop()
        self.codigo_saida = 0
        self.encerramento_solicitado = False
        self.inicio_monotonic = time.monotonic()
        self.primeiro_pad_monotonic: float | None = None
        self.ultima_entrada_monotonic = self.inicio_monotonic
        self.pids_descobertos: set[int] = set()
        self.audio_buffers = {pid: 0 for pid in self.pids_esperados}
        self.frames_video_entrada = 0
        self.frames_video_saida = 0
        self.periodo_frame_ns = periodo_frame_ns(configuracao.formato)
        self.compensacao_aac: CompensacaoAac | None = None
        self.video_conectado = False
        self.bins_dinamicos: list[Gst.Element] = []
        self.filas_dinamicas: list[Gst.Element] = []
        self.destinos_interleave: dict[int, Gst.Pad] = {}
        self.destinos_por_pid: dict[int, Gst.Pad] = {}
        self._montar_pipeline()

    @property
    def pids_esperados(self) -> set[int]:
        return {entrada.pid for entrada in self.mapa}

    def _montar_pipeline(self) -> None:
        self.configuracao.saida.parent.mkdir(parents=True, exist_ok=True)
        self._montar_entrada()
        self._montar_audio_comum()
        self._montar_video()
        self._montar_mux_saida()
        self._montar_pares_audio()

    def _montar_entrada(self) -> None:
        self.fonte = criar_elemento("srtsrc", "entrada_srt")
        self.demux = criar_elemento("tsdemux", "demux_ts")
        self.fonte.set_property("uri", f"srt://:{self.configuracao.porta}?mode=listener")
        self.pipeline.add(self.fonte)
        self.pipeline.add(self.demux)
        ligar_elementos(self.fonte, self.demux)
        self.demux.connect("pad-added", self._ao_descobrir_pad_demux)

    def _montar_audio_comum(self) -> None:
        self.interleave = criar_elemento("interleave", "audio_16ch")
        self.interleave.set_property("channel-positions-from-input", False)
        caps = criar_elemento("capsfilter", "caps_audio_16ch")
        caps.set_property("caps", Gst.Caps.from_string(CAPS_AUDIO_16))
        self.audio_tee = criar_elemento("tee", "audio_tee")
        for elemento in (self.interleave, caps, self.audio_tee):
            self.pipeline.add(elemento)
        ligar_elementos(self.interleave, caps, self.audio_tee)
        self.destinos_interleave = {
            canal: solicitar_pad(self.interleave, f"sink_{canal - 1}")
            for canal in range(1, 17)
        }

    def _montar_video(self) -> None:
        descricao = (
            "queue ! h264parse ! avdec_h264 name=decoder_video ! "
            "identity name=video_raw ! "
            f"{caps_video_encoder(self.configuracao.formato)} ! "
            f"{descricao_encoder_video(self.configuracao.formato)} ! "
            "h264parse name=parse_video_saida config-interval=-1 ! "
            "video/x-h264,stream-format=byte-stream,alignment=au ! queue"
        )
        self.video_bin = Gst.parse_bin_from_description(descricao, True)
        self.pipeline.add(self.video_bin)
        decoder = self.video_bin.get_by_name("decoder_video")
        encoder = self.video_bin.get_by_name("encoder_video")
        parser_saida = self.video_bin.get_by_name("parse_video_saida")
        if decoder is None or encoder is None or parser_saida is None:
            raise ErroConfiguracao("montar bin de vídeo: elementos internos ausentes")
        pad_entrada_encoder = exigir_pad_estatico(encoder, "sink")
        pad_saida_encoder = exigir_pad_estatico(encoder, "src")
        self._instalar_diagnostico_pts(pad_entrada_encoder, "encoder_input")
        self._instalar_diagnostico_pts(pad_saida_encoder, "encoder_output")
        self._instalar_log_caps(exigir_pad_estatico(decoder, "src"), "video_input_caps")
        self._instalar_log_caps(pad_entrada_encoder, "video_encoder_input_caps")
        self._instalar_log_caps(exigir_pad_estatico(parser_saida, "src"), "video_output_caps")

    def _montar_mux_saida(self) -> None:
        self.mux = criar_elemento("mpegtsmux", "ts_mux")
        self.mux.set_property("alignment", 7)
        tee = criar_elemento("tee", "saida_tee")
        fila_arquivo = criar_elemento("queue", "fila_arquivo")
        arquivo = criar_elemento("filesink", "arquivo_ts")
        arquivo.set_property("location", str(self.configuracao.saida))
        arquivo.set_property("sync", False)
        for elemento in (self.mux, tee, fila_arquivo, arquivo):
            self.pipeline.add(elemento)
        ligar_elementos(self.mux, tee)
        ligar_elementos(tee, fila_arquivo, arquivo)
        self._ligar_bin_ao_mux(self.video_bin, PID_VIDEO)
        if self.configuracao.saida_srt is not None:
            self._montar_saida_srt(tee, self.configuracao.saida_srt)

    def _montar_saida_srt(self, tee: Gst.Element, uri: str) -> None:
        fila = criar_elemento("queue", "fila_saida_srt")
        sink = criar_elemento("srtsink", "saida_srt")
        sink.set_property("uri", uri)
        sink.set_property("sync", False)
        self.pipeline.add(fila)
        self.pipeline.add(sink)
        ligar_elementos(tee, fila, sink)

    def _montar_pares_audio(self) -> None:
        for par in range(8):
            bin_par = self._criar_bin_par(par)
            self.pipeline.add(bin_par)
            ligar_elementos(self.audio_tee, bin_par)
            self._ligar_bin_ao_mux(bin_par, 0x101 + par)

    def _criar_bin_par(self, par: int) -> Gst.Bin:
        # Montado em código (não parse_bin): o audiomixmatrix em modo manual só negocia
        # caps depois que a matriz está definida, e o parse liga os elementos antes.
        nome_matriz = f"matriz_{par}"
        if self.backend_matriz == "audiomixmatrix":
            filtro = criar_elemento("audiomixmatrix", nome_matriz)
            configurar_audiomixmatrix(filtro, matriz_par(par))
        else:
            filtro = criar_elemento("audioconvert", nome_matriz)
            filtro.set_property("mix-matrix", criar_gst_value_array(matriz_par(par)))
        caps = criar_elemento("capsfilter", f"caps_par_{par}")
        caps.set_property("caps", Gst.Caps.from_string(CAPS_AUDIO_2))
        encoder = criar_elemento("avenc_aac", f"encoder_aac_{par}")
        encoder.set_property("bitrate", 192000)
        elementos = (
            criar_elemento("queue", f"fila_par_{par}"),
            filtro,
            caps,
            encoder,
            self._criar_compensacao_aac(par),
            criar_elemento("aacparse", f"aacparse_{par}"),
            criar_elemento("queue", f"fila_saida_par_{par}"),
        )
        bin_par = Gst.Bin.new(f"par_{par}")
        for elemento in elementos:
            bin_par.add(elemento)
        ligar_elementos(*elementos)
        bin_par.add_pad(Gst.GhostPad.new("sink", exigir_pad_estatico(elementos[0], "sink")))
        bin_par.add_pad(Gst.GhostPad.new("src", exigir_pad_estatico(elementos[-1], "src")))
        return bin_par

    def _ligar_bin_ao_mux(self, bin_origem: Gst.Element, pid: int) -> None:
        origem = exigir_pad_estatico(bin_origem, "src")
        destino = solicitar_pad(self.mux, f"sink_{pid}")
        ligar_pad(origem, destino, f"ligar {bin_origem.name} ao PID 0x{pid:03x}")

    def _criar_compensacao_aac(self, par: int) -> Gst.Element:
        identidade = criar_elemento("identity", f"compensacao_aac_{par}")
        self.compensacao_aac = instalar_compensacao_aac(
            identidade,
            self.configuracao.compensar_atraso_aac_amostras,
        )
        if par == 0:
            self.logger.emitir(
                "INFO",
                "aac_delay_compensation",
                samples=self.compensacao_aac.amostras,
                sample_rate_hz=self.compensacao_aac.taxa_audio_hz,
                delay_ns=self.compensacao_aac.atraso_ns,
                enabled=self.compensacao_aac.habilitada,
                method="identity_handoff_pts_shift",
            )
        return identidade

    def _ao_descobrir_pad_demux(self, _demux: Gst.Element, pad: Gst.Pad) -> None:
        try:
            self._processar_pad_demux(pad)
        except (ErroConfiguracao, GLib.Error, RuntimeError, ValueError) as error:
            self.logger.emitir("ERROR", "pad_link", pad=pad.name, error=str(error))
            self.codigo_saida = 1
            GLib.idle_add(self.solicitar_encerramento, "erro ao ligar pad")

    def _processar_pad_demux(self, pad: Gst.Pad) -> None:
        pid = extrair_pid(pad.name)
        caps = pad.get_current_caps() or pad.query_caps(None)
        self.logger.emitir(
            "INFO",
            "pad_discovered",
            pad=pad.name,
            pid=f"0x{pid:03x}" if pid is not None else None,
            caps=caps.to_string(),
        )
        if pid is None:
            self._descartar_pad(pad, "PID não reconhecido no nome")
            return
        if self.primeiro_pad_monotonic is None:
            self.primeiro_pad_monotonic = time.monotonic()
        if pid in self.destinos_por_pid:
            self._religar_pid(pad, pid)
            return
        if pid == PID_VIDEO:
            self._ligar_video(pad)
            return
        if pid not in self.pids_esperados:
            self._descartar_pad(pad, f"PID 0x{pid:03x} fora do mapa")
            return
        self._ligar_audio(pad, pid)

    def _religar_pid(self, pad: Gst.Pad, pid: int) -> None:
        # Uma nova versão de PAT/PMT faz o tsdemux recriar os pads do programa; o ramo
        # já montado para o PID é reaproveitado em vez de duplicado.
        destino = self.destinos_por_pid[pid]
        anterior = destino.get_peer()
        if anterior is not None:
            anterior.unlink(destino)
        ligar_pad(pad, destino, f"religar PID 0x{pid:03x}")
        if pid == PID_VIDEO:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_entrada_generica)
        else:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_audio_pid, pid)
        self.logger.emitir("WARN", "pid_relinked", pid=f"0x{pid:03x}", pad=pad.name)

    def _ligar_video(self, pad: Gst.Pad) -> None:
        destino = exigir_pad_estatico(self.video_bin, "sink")
        ligar_pad(pad, destino, "ligar vídeo demux")
        self.destinos_por_pid[PID_VIDEO] = destino
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_entrada_generica)
        self.video_conectado = True
        self.logger.emitir("INFO", "map_applied", pid="0x100", tipo="video", para="encoder_video")

    def _ligar_audio(self, pad: Gst.Pad, pid: int) -> None:
        # Elementos direto no pipeline (sem bin): os pads do deinterleave são ligados
        # depois a filas do pipeline, e pads não atravessam a fronteira de um bin.
        nome = f"audio_pid_{pid:03x}"
        caps = criar_elemento("capsfilter", f"caps_pid_{pid:03x}")
        caps.set_property("caps", Gst.Caps.from_string(CAPS_AUDIO_2))
        decoder = criar_elemento("avdec_aac", f"decoder_{pid:03x}")
        split = criar_elemento("deinterleave", f"split_{pid:03x}")
        elementos = (
            criar_elemento("queue", f"fila_pid_{pid:03x}"),
            criar_elemento("aacparse", f"aacparse_{pid:03x}"),
            decoder,
            criar_elemento("audioconvert", f"conv_pid_{pid:03x}"),
            caps,
            split,
        )
        split.connect("pad-added", self._ao_descobrir_canal, pid)
        self._instalar_log_caps(exigir_pad_estatico(decoder, "src"), "audio_decoded_caps", pid)
        for elemento in elementos:
            self.pipeline.add(elemento)
        ligar_elementos(*elementos)
        destino = exigir_pad_estatico(elementos[0], "sink")
        ligar_pad(pad, destino, f"ligar PID 0x{pid:03x} ao decoder")
        self.destinos_por_pid[pid] = destino
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_audio_pid, pid)
        for elemento in elementos:
            if not elemento.sync_state_with_parent():
                raise ErroConfiguracao(f"PID 0x{pid:03x}: sincronizar estado de {elemento.name}")
        self.pids_descobertos.add(pid)
        self.logger.emitir("INFO", "audio_pid_connected", pid=f"0x{pid:03x}", bin=nome)

    def _ao_descobrir_canal(
        self,
        _split: Gst.Element,
        pad: Gst.Pad,
        pid: int,
    ) -> None:
        try:
            canal_origem = extrair_indice_pad(pad.name)
            entrada = self._entrada_mapa(pid, canal_origem)
            self._ligar_canal_interleave(pad, entrada)
        except (ErroConfiguracao, RuntimeError, ValueError) as error:
            self.logger.emitir(
                "ERROR",
                "channel_link",
                pid=f"0x{pid:03x}",
                pad=pad.name,
                error=str(error),
            )
            self.codigo_saida = 1
            GLib.idle_add(self.solicitar_encerramento, "erro ao ligar canal")

    def _entrada_mapa(self, pid: int, canal_origem: int) -> EntradaMapa:
        for entrada in self.mapa:
            if entrada.pid == pid and entrada.canal_origem == canal_origem:
                return entrada
        raise ErroConfiguracao(
            f"mapa ausente para PID 0x{pid:03x}, canal_origem {canal_origem}"
        )

    def _ligar_canal_interleave(self, pad: Gst.Pad, entrada: EntradaMapa) -> None:
        fila = criar_elemento("queue", f"fila_canal_{entrada.para}")
        self.pipeline.add(fila)
        self.filas_dinamicas.append(fila)
        ligar_pad(pad, exigir_pad_estatico(fila, "sink"), "ligar deinterleave à fila")
        ligar_pad(
            exigir_pad_estatico(fila, "src"),
            self.destinos_interleave[entrada.para],
            f"ligar canal ao destino {entrada.para}",
        )
        if not fila.sync_state_with_parent():
            raise ErroConfiguracao(f"canal {entrada.para}: sincronizar fila")
        self.logger.emitir(
            "INFO",
            "map_applied",
            pid=f"0x{entrada.pid:03x}",
            canal_origem=entrada.canal_origem,
            para=entrada.para,
        )

    def _descartar_pad(self, pad: Gst.Pad, motivo: str) -> None:
        fila = criar_elemento("queue", f"fila_descartar_{len(self.filas_dinamicas)}")
        sink = criar_elemento("fakesink", f"descartar_{len(self.filas_dinamicas)}")
        sink.set_property("sync", False)
        self.pipeline.add(fila)
        self.pipeline.add(sink)
        self.filas_dinamicas.extend((fila, sink))
        ligar_elementos(fila, sink)
        ligar_pad(pad, exigir_pad_estatico(fila, "sink"), "ligar pad descartado")
        fila.sync_state_with_parent()
        sink.sync_state_with_parent()
        self.logger.emitir("WARN", "pad_ignored", pad=pad.name, motivo=motivo)

    def _probe_entrada_generica(
        self,
        _pad: Gst.Pad,
        _info: Gst.PadProbeInfo,
    ) -> Gst.PadProbeReturn:
        self.ultima_entrada_monotonic = time.monotonic()
        return Gst.PadProbeReturn.OK

    def _probe_audio_pid(
        self,
        _pad: Gst.Pad,
        _info: Gst.PadProbeInfo,
        pid: int,
    ) -> Gst.PadProbeReturn:
        self.ultima_entrada_monotonic = time.monotonic()
        self.audio_buffers[pid] += 1
        return Gst.PadProbeReturn.OK

    def _instalar_diagnostico_pts(self, pad: Gst.Pad, etapa: str) -> None:
        estado = EstadoPts(etapa)
        pad.add_probe(Gst.PadProbeType.BUFFER, self._probe_pts_video, estado)

    def _probe_pts_video(
        self,
        _pad: Gst.Pad,
        info: Gst.PadProbeInfo,
        estado: EstadoPts,
    ) -> Gst.PadProbeReturn:
        buffer = info.get_buffer()
        if buffer is None:
            return Gst.PadProbeReturn.OK
        estado.quadros += 1
        self._contar_frame_video(estado.etapa)
        pts_ns = int(buffer.pts)
        if estado.quadros <= PRIMEIROS_PTS_A_LOGAR:
            self._logar_pts_inicial(estado, pts_ns)
        self._verificar_delta_pts(estado, pts_ns)
        return Gst.PadProbeReturn.OK

    def _contar_frame_video(self, etapa: str) -> None:
        if etapa == "encoder_input":
            self.frames_video_entrada += 1
            return
        self.frames_video_saida += 1

    def _logar_pts_inicial(self, estado: EstadoPts, pts_ns: int) -> None:
        pts_valido = pts_ns != Gst.CLOCK_TIME_NONE
        self.logger.emitir(
            "INFO",
            "video_pts",
            stage=estado.etapa,
            frame=estado.quadros,
            pts_ns=pts_ns if pts_valido else None,
            pts_ms=round(pts_ns / Gst.MSECOND, 3) if pts_valido else None,
        )

    def _verificar_delta_pts(self, estado: EstadoPts, pts_ns: int) -> None:
        if pts_ns == Gst.CLOCK_TIME_NONE:
            self._logar_pts_irregular(
                estado,
                {"reason": "missing_pts", "delta_ns": None},
            )
            return
        anterior = estado.pts_anterior_ns
        estado.pts_anterior_ns = pts_ns
        if anterior is None:
            return
        delta_ns = pts_ns - anterior
        if abs(delta_ns - self.periodo_frame_ns) <= TOLERANCIA_PTS_NS:
            return
        self._logar_pts_irregular(
            estado,
            {
                "reason": "delta_out_of_range",
                "previous_pts_ns": anterior,
                "pts_ns": pts_ns,
                "delta_ns": delta_ns,
            },
        )

    def _logar_pts_irregular(
        self,
        estado: EstadoPts,
        campos: Mapping[str, object],
    ) -> None:
        self.logger.emitir(
            "WARN",
            "pts_irregular",
            stage=estado.etapa,
            frame=estado.quadros,
            expected_delta_ns=self.periodo_frame_ns,
            tolerance_ns=TOLERANCIA_PTS_NS,
            **campos,
        )

    def _instalar_log_caps(self, pad: Gst.Pad, operation: str, pid: int | None = None) -> None:
        def observar(_pad: Gst.Pad, info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
            evento = info.get_event()
            if evento is not None and evento.type == Gst.EventType.CAPS:
                caps = evento.parse_caps()
                campos: dict[str, object] = {"caps": caps.to_string()}
                if pid is not None:
                    campos["pid"] = f"0x{pid:03x}"
                self.logger.emitir("INFO", operation, **campos)
            return Gst.PadProbeReturn.OK

        pad.add_probe(Gst.PadProbeType.EVENT_DOWNSTREAM, observar)

    def _verificar_tempos(self) -> bool:
        if self.encerramento_solicitado:
            return True
        agora = time.monotonic()
        sem_entrada_ms = (agora - self.ultima_entrada_monotonic) * 1000
        if sem_entrada_ms >= self.configuracao.encerrar_sem_entrada_ms:
            self.logger.emitir(
                "INFO",
                "input_timeout",
                sem_entrada_ms=round(sem_entrada_ms),
                limite_ms=self.configuracao.encerrar_sem_entrada_ms,
            )
            self.solicitar_encerramento("entrada inativa")
            return True
        self._verificar_pids_ausentes(agora)
        return True

    def _verificar_pids_ausentes(self, agora: float) -> None:
        if self.primeiro_pad_monotonic is None:
            return
        decorrido = agora - self.primeiro_pad_monotonic
        ausentes = self.pids_esperados - self.pids_descobertos
        if decorrido < self.configuracao.timeout_pid_segundos or not ausentes:
            return
        for pid in sorted(ausentes):
            self.logger.emitir(
                "ERROR",
                "mapped_pid_missing",
                pid=f"0x{pid:03x}",
                timeout_segundos=self.configuracao.timeout_pid_segundos,
            )
        self.codigo_saida = 1
        self.solicitar_encerramento("PID mapeado ausente")

    def solicitar_encerramento(self, motivo: str) -> bool:
        if self.encerramento_solicitado:
            return False
        self.encerramento_solicitado = True
        self.logger.emitir("INFO", "shutdown_requested", motivo=motivo)
        if not self.pipeline.send_event(Gst.Event.new_eos()):
            self.logger.emitir("ERROR", "send_eos", error="pipeline rejeitou EOS")
            self.codigo_saida = 1
            self.loop.quit()
            return False
        GLib.timeout_add_seconds(10, self._forcar_encerramento)
        return False

    def _forcar_encerramento(self) -> bool:
        if not self.loop.is_running():
            return False
        self.logger.emitir("ERROR", "eos_timeout", timeout_segundos=10)
        self.codigo_saida = 1
        self.loop.quit()
        return False

    def _receber_bus(self, _bus: Gst.Bus, mensagem: Gst.Message) -> None:
        if mensagem.type == Gst.MessageType.ERROR:
            erro, detalhe = mensagem.parse_error()
            self.logger.emitir(
                "ERROR",
                "pipeline_error",
                source=mensagem.src.name if mensagem.src is not None else None,
                error=str(erro),
                debug=detalhe,
            )
            self.codigo_saida = 1
            self.loop.quit()
        elif mensagem.type == Gst.MessageType.EOS:
            self.logger.emitir("INFO", "eos", source="pipeline")
            self.loop.quit()

    def executar(self) -> int:
        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._receber_bus)
        GLib.timeout_add(250, self._verificar_tempos)
        self._instalar_sinais()
        retorno = self.pipeline.set_state(Gst.State.PLAYING)
        if retorno == Gst.StateChangeReturn.FAILURE:
            raise RuntimeError("pipeline recusou o estado PLAYING")
        self.logger.emitir(
            "INFO",
            "pipeline_started",
            listener=f"srt://:{self.configuracao.porta}",
            output=str(self.configuracao.saida),
            matrix_backend=self.backend_matriz,
        )
        try:
            self.loop.run()
        finally:
            self.pipeline.set_state(Gst.State.NULL)
            bus.remove_signal_watch()
            self._logar_resultado()
        return self.codigo_saida

    def _instalar_sinais(self) -> None:
        def tratar_sinal(numero: int, _frame: object) -> None:
            GLib.idle_add(self.solicitar_encerramento, f"sinal {numero}")

        signal.signal(signal.SIGINT, tratar_sinal)
        signal.signal(signal.SIGTERM, tratar_sinal)

    def _logar_resultado(self) -> None:
        ausentes = self.pids_esperados - self.pids_descobertos
        if ausentes or not self.video_conectado:
            self.codigo_saida = 1
        self.logger.emitir(
            "INFO" if self.codigo_saida == 0 else "ERROR",
            "final_counters",
            frames_video_entrada=self.frames_video_entrada,
            frames_video_saida=self.frames_video_saida,
            buffers_audio_por_pid={
                f"0x{pid:03x}": quantidade
                for pid, quantidade in sorted(self.audio_buffers.items())
            },
            pids_ausentes=[f"0x{pid:03x}" for pid in sorted(ausentes)],
            video_presente=self.video_conectado,
            exit_code=self.codigo_saida,
        )


def extrair_pid(nome_pad: str) -> int | None:
    resultado = PID_PAD_RE.search(nome_pad)
    return int(resultado.group(1), 16) if resultado is not None else None


def extrair_indice_pad(nome_pad: str) -> int:
    trecho = nome_pad.rsplit("_", maxsplit=1)[-1]
    try:
        indice = int(trecho)
    except ValueError as error:
        raise ErroConfiguracao(f"pad de canal sem índice: {nome_pad}") from error
    if indice not in (0, 1):
        raise ErroConfiguracao(f"canal de origem inesperado no pad {nome_pad}")
    return indice


def main() -> int:
    Gst.init(None)
    try:
        configuracao = ler_configuracao()
        mapa = carregar_mapa(configuracao.mapa)
        return Motor(configuracao, mapa).executar()
    except (ErroConfiguracao, GLib.Error, OSError, RuntimeError, ValueError) as error:
        programa = "etapa4"
        LoggerJson(programa).emitir("ERROR", "startup", error=str(error))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
