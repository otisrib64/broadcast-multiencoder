#!/usr/bin/env python3
"""Etapa 5: um encode de vídeo e um de áudio compartilhados por N destinos.

Entrada SRT (MPEG-TS) → vídeo (PID 0x100) e o par estéreo do mix comum → um
x264enc e um avenc_aac → tee → um bin por destino (fila limitada + mux + sink).
"""
from __future__ import annotations

import argparse
import signal
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Final

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstVideo", "1.0")
from gi.repository import GLib, Gst, GstVideo  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
from destino import Destino, Protocolo, SaidaDestino, TipoAmostra  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "02-srt"))
from compensacao import (  # noqa: E402
    ATRASO_AAC_PADRAO_AMOSTRAS,
    amostras_nao_negativas,
    instalar_compensacao_aac,
)
from motor_poc import (  # noqa: E402
    PID_VIDEO,
    Formato,
    LoggerJson,
    caps_video_encoder,
    criar_elemento,
    descricao_encoder_video,
    exigir_pad_estatico,
    extrair_pid,
    ligar_elementos,
    ligar_pad,
)

CAPS_AUDIO_ESTEREO: Final[str] = (
    "audio/x-raw,format=F32LE,layout=interleaved,rate=48000,channels=2"
)
# appsink por destino: nunca bloqueia o tee; se o destino não consome, descarta.
APPSINK_MAX_BUFFERS: Final[int] = 240
TIMEOUT_EOS_S: Final[int] = 10


@dataclass(frozen=True)
class Configuracao:
    porta: int
    formato: Formato
    pid_audio: int
    destinos: tuple[Destino, ...]
    compensar_atraso_aac_amostras: int
    encerrar_sem_entrada_ms: int


def parsear_destino(valor: str) -> Destino:
    nome, separador, url = valor.partition("=")
    if not separador or not nome or not url:
        raise argparse.ArgumentTypeError("use NOME=URL (rtmp://, srt:// ou file://)")
    protocolos: dict[str, Protocolo] = {"rtmp://": "rtmp", "srt://": "srt", "file://": "arquivo"}
    for prefixo, protocolo in protocolos.items():
        if url.startswith(prefixo):
            endereco = url.removeprefix("file://") if protocolo == "arquivo" else url
            return Destino(nome, protocolo, endereco)
    raise argparse.ArgumentTypeError(f"protocolo não suportado: {url}")


def ler_configuracao() -> Configuracao:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--porta", type=int, default=9000)
    parser.add_argument("--formato", choices=("p", "i"), default="p")
    parser.add_argument("--pid-audio", type=lambda v: int(v, 0), default=0x101,
                        help="PID do par estéreo do mix comum (padrão 0x101 = canais 1–2)")
    parser.add_argument("--destino", type=parsear_destino, action="append", required=True)
    parser.add_argument("--compensar-atraso-aac-amostras", type=amostras_nao_negativas,
                        default=ATRASO_AAC_PADRAO_AMOSTRAS)
    parser.add_argument("--encerrar-sem-entrada-ms", type=int, default=3000)
    argumentos = parser.parse_args()
    nomes = [destino.nome for destino in argumentos.destino]
    if len(set(nomes)) != len(nomes):
        parser.error("nomes de destino repetidos")
    return Configuracao(
        argumentos.porta, argumentos.formato, argumentos.pid_audio,
        tuple(argumentos.destino), argumentos.compensar_atraso_aac_amostras,
        argumentos.encerrar_sem_entrada_ms,
    )


class Multidestino:
    def __init__(self, configuracao: Configuracao) -> None:
        self.configuracao = configuracao
        self.logger = LoggerJson("multidestino")
        self.loop = GLib.MainLoop()
        self.destinos_por_pid: dict[int, Gst.Pad] = {}
        self.saidas: dict[str, SaidaDestino] = {}
        self.appsinks_video: list[Gst.Element] = []
        self.ultimo_buffer_entrada: float | None = None
        self.codigo_saida = 0
        self.encerrando = False
        self._montar()

    def _montar(self) -> None:
        # Parte fixa num único parse_launch: os tee ficam no nível do pipeline, o mesmo
        # dos bins de destino, então seus pads podem ser ligados sem ghost pads extras.
        formato = self.configuracao.formato
        descricao = (
            f"srtsrc name=entrada_srt uri=srt://:{self.configuracao.porta}?mode=listener "
            "! tsdemux name=demux "
            "queue name=entrada_video ! h264parse ! avdec_h264 ! "
            f"{caps_video_encoder(formato)} ! {descricao_encoder_video(formato)} ! "
            "h264parse config-interval=-1 ! tee name=tee_video allow-not-linked=true "
            f"queue name=entrada_audio ! aacparse ! avdec_aac ! audioconvert ! {CAPS_AUDIO_ESTEREO} ! "
            "avenc_aac name=encoder_aac bitrate=192000 ! identity name=compensacao_aac ! "
            "aacparse ! tee name=tee_audio allow-not-linked=true"
        )
        pipeline = Gst.parse_launch(descricao)
        if not isinstance(pipeline, Gst.Pipeline):
            raise RuntimeError("parse_launch não criou um pipeline")
        self.pipeline = pipeline
        self.destinos_por_pid[PID_VIDEO] = self._pad("entrada_video", "sink")
        self.destinos_por_pid[self.configuracao.pid_audio] = self._pad("entrada_audio", "sink")
        compensacao = instalar_compensacao_aac(
            self._elemento("compensacao_aac"), self.configuracao.compensar_atraso_aac_amostras
        )
        self.logger.emitir("INFO", "aac_delay_compensation", samples=compensacao.amostras,
                           delay_ns=compensacao.atraso_ns, method="identity_handoff_pts_shift")
        self._elemento("demux").connect("pad-added", self._ao_descobrir_pad)
        for destino in self.configuracao.destinos:
            self._montar_destino(destino, self._elemento("tee_video"), self._elemento("tee_audio"))

    def _elemento(self, nome: str) -> Gst.Element:
        elemento = self.pipeline.get_by_name(nome)
        if elemento is None:
            raise RuntimeError(f"elemento {nome} ausente")
        return elemento

    def _pad(self, nome_elemento: str, nome_pad: str) -> Gst.Pad:
        return exigir_pad_estatico(self._elemento(nome_elemento), nome_pad)

    def _montar_destino(self, destino: Destino, tee_video: Gst.Element, tee_audio: Gst.Element) -> None:
        saida = SaidaDestino(destino, self.logger, self._pedir_keyframe, self._ao_encerrar_destino)
        self.saidas[destino.nome] = saida
        for tipo, tee in (("video", tee_video), ("audio", tee_audio)):
            appsink = self._criar_appsink(destino, tipo, saida)
            ligar_pad(tee.request_pad_simple("src_%u"), exigir_pad_estatico(appsink, "sink"),
                      f"{destino.nome}: tee de {tipo}")
        self.logger.emitir("INFO", "destination_configured", destino=destino.nome,
                           protocolo=destino.protocolo)

    def _criar_appsink(self, destino: Destino, tipo: TipoAmostra, saida: SaidaDestino) -> Gst.Element:
        appsink = criar_elemento("appsink", f"appsink_{tipo}_{destino.nome}")
        for propriedade, valor in (("sync", False), ("async", False), ("emit-signals", True),
                                   ("drop", True), ("max-buffers", APPSINK_MAX_BUFFERS)):
            appsink.set_property(propriedade, valor)
        appsink.connect("new-sample", self._ao_receber_amostra, saida, tipo)
        self.pipeline.add(appsink)
        if tipo == "video":
            self.appsinks_video.append(appsink)
        return appsink

    @staticmethod
    def _ao_receber_amostra(appsink: Gst.Element, saida: SaidaDestino, tipo: TipoAmostra) -> Gst.FlowReturn:
        amostra = appsink.emit("pull-sample")
        if amostra is not None:
            saida.entregar(tipo, amostra)
        return Gst.FlowReturn.OK

    def _pedir_keyframe(self) -> None:
        evento = GstVideo.video_event_new_upstream_force_key_unit(Gst.CLOCK_TIME_NONE, True, 0)
        if self.appsinks_video:
            self.appsinks_video[0].send_event(evento)

    def _ao_encerrar_destino(self, nome: str) -> None:
        if all(saida.estado == "encerrado" for saida in self.saidas.values()):
            self._logar_contadores()
            self.loop.quit()

    def _logar_contadores(self) -> None:
        for nome, saida in self.saidas.items():
            c = saida.contadores
            self.logger.emitir("INFO", "destination_counters", destino=nome, enviados=c.enviados,
                               falhas=c.falhas, descartados_sem_conexao=c.descartados_sem_conexao,
                               descartados_ate_keyframe=c.descartados_ate_keyframe)

    def _ao_descobrir_pad(self, _demux: Gst.Element, pad: Gst.Pad) -> None:
        pid = extrair_pid(pad.name)
        destino = self.destinos_por_pid.get(pid) if pid is not None else None
        if destino is None:
            self._descartar_pad(pad)
            return
        anterior = destino.get_peer()
        if anterior is not None:
            anterior.unlink(destino)
            self.logger.emitir("WARN", "pid_relinked", pid=f"0x{pid:03x}", pad=pad.name)
        ligar_pad(pad, destino, f"PID 0x{pid:03x}")
        if pid == PID_VIDEO:
            pad.add_probe(Gst.PadProbeType.BUFFER, self._marcar_entrada)
        self.logger.emitir("INFO", "pid_connected", pid=f"0x{pid:03x}", pad=pad.name)

    def _descartar_pad(self, pad: Gst.Pad) -> None:
        sink = Gst.ElementFactory.make("fakesink", None)
        if sink is None:
            raise RuntimeError("fakesink indisponível")
        sink.set_property("async", False)
        self.pipeline.add(sink)
        sink.sync_state_with_parent()
        ligar_pad(pad, exigir_pad_estatico(sink, "sink"), f"descartar {pad.name}")

    def _marcar_entrada(self, _pad: Gst.Pad, _info: Gst.PadProbeInfo) -> Gst.PadProbeReturn:
        self.ultimo_buffer_entrada = time.monotonic()
        return Gst.PadProbeReturn.OK

    def _vigiar_entrada(self) -> bool:
        if self.ultimo_buffer_entrada is None or self.encerrando:
            return True
        ocioso_ms = (time.monotonic() - self.ultimo_buffer_entrada) * 1000
        if ocioso_ms >= self.configuracao.encerrar_sem_entrada_ms:
            self.encerrar("entrada ociosa")
        return True

    def encerrar(self, motivo: str) -> None:
        if self.encerrando:
            return
        self.encerrando = True
        self.logger.emitir("INFO", "shutdown_requested", motivo=motivo)
        self.pipeline.send_event(Gst.Event.new_eos())
        GLib.timeout_add_seconds(TIMEOUT_EOS_S, self._estourou_eos)

    def _estourou_eos(self) -> bool:
        self.logger.emitir("ERROR", "eos_timeout", timeout_segundos=TIMEOUT_EOS_S)
        self.codigo_saida = 1
        self.loop.quit()
        return False

    def _ao_receber_mensagem(self, _bus: Gst.Bus, mensagem: Gst.Message) -> None:
        if mensagem.type == Gst.MessageType.EOS:
            self.logger.emitir("INFO", "eos", source="pipeline")
            for saida in self.saidas.values():
                saida.finalizar()
        elif mensagem.type == Gst.MessageType.ERROR:
            erro, debug = mensagem.parse_error()
            self.logger.emitir("ERROR", "pipeline_error", origem=mensagem.src.get_name(),
                               error=erro.message, debug=debug)
            self.codigo_saida = 1
            self.loop.quit()

    def executar(self) -> int:
        bus = self.pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._ao_receber_mensagem)
        GLib.timeout_add(250, self._vigiar_entrada)
        for sinal in (signal.SIGINT, signal.SIGTERM):
            GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, sinal, lambda: self.encerrar("sinal") or True)
        if self.pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            self.logger.emitir("ERROR", "startup", error="pipeline recusou PLAYING")
            return 1
        self.logger.emitir("INFO", "pipeline_started", destinos=[d.nome for d in self.configuracao.destinos],
                           encoders_video=1, encoders_audio=1)
        for saida in self.saidas.values():
            saida.iniciar()
        self.loop.run()
        self.pipeline.set_state(Gst.State.NULL)
        return self.codigo_saida


def main() -> int:
    Gst.init(None)
    return Multidestino(ler_configuracao()).executar()


if __name__ == "__main__":
    raise SystemExit(main())
