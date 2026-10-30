"""Saída de um destino num pipeline próprio, isolado do encode.

O pipeline principal entrega amostras já codificadas (via appsink) e ignora o
resultado: erro, lentidão ou queda do destino ficam contidos aqui. Ao falhar, o
pipeline do destino é descartado e recriado com espera progressiva; ao voltar, o
vídeo recomeça num keyframe.
"""
from __future__ import annotations

import random
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Final, Literal, Protocol

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

Protocolo = Literal["rtmp", "srt", "arquivo"]
Estado = Literal["conectando", "transmitindo", "reconectando", "encerrando", "encerrado"]
TipoAmostra = Literal["video", "audio"]

BACKOFF_INICIAL_S: Final[float] = 1.0
BACKOFF_MAXIMO_S: Final[float] = 30.0
JITTER: Final[float] = 0.2
# Cada appsrc segura no máximo 2 s; acima disso descarta o mais antigo (destino lento).
FILA_DESTINO_MAX_NS: Final[int] = 2 * Gst.SECOND
APPSRC_LEAKY_DOWNSTREAM: Final[int] = 2
INTERVALO_VIGIA_CONEXAO_MS: Final[int] = 500
# Prova de conexão viva: o servidor RTMP respondeu / o SRT completou o handshake e enviou.
CAMPO_STATS_CONEXAO: Final[dict[str, str]] = {"rtmp": "in-bytes-total", "srt": "bytes-sent-total"}


class Logger(Protocol):
    def emitir(self, level: str, operation: str, **campos: object) -> None: ...


@dataclass(frozen=True)
class Destino:
    nome: str
    protocolo: Protocolo
    endereco: str


@dataclass
class Contadores:
    enviados: dict[str, int] = field(default_factory=lambda: {"video": 0, "audio": 0})
    descartados_sem_conexao: int = 0
    descartados_ate_keyframe: int = 0
    falhas: int = 0


def proximo_backoff_s(tentativa: int, sorteio: float) -> float:
    """Espera antes da tentativa `tentativa` (1, 2, …): exponencial com teto e jitter ±20 %."""
    base = min(BACKOFF_MAXIMO_S, BACKOFF_INICIAL_S * 2 ** (tentativa - 1))
    return base * (1 - JITTER + 2 * JITTER * sorteio)


def descricao_pipeline(destino: Destino) -> str:
    fontes = (
        "appsrc name=video format=time is-live=true ! h264parse ! mux.{pad_video} "
        "appsrc name=audio format=time is-live=true ! aacparse ! mux.{pad_audio} "
    )
    if destino.protocolo == "rtmp":
        saida = f"flvmux name=mux streamable=true ! rtmp2sink name=sink sync=false location={destino.endereco}"
        return fontes.format(pad_video="video", pad_audio="audio") + saida
    sink = (f'srtsink name=sink sync=false uri="{destino.endereco}"' if destino.protocolo == "srt"
            else f"filesink name=sink sync=false location={destino.endereco}")
    saida = f"mpegtsmux name=mux alignment=7 ! {sink}"
    return fontes.format(pad_video="sink_256", pad_audio="sink_257") + saida


class SaidaDestino:
    def __init__(
        self,
        destino: Destino,
        logger: Logger,
        pedir_keyframe: Callable[[], None],
        ao_encerrar: Callable[[str], None],
    ) -> None:
        self.destino = destino
        self.logger = logger
        self.pedir_keyframe = pedir_keyframe
        self.ao_encerrar = ao_encerrar
        self.contadores = Contadores()
        self.estado: Estado = "conectando"
        self.tentativa = 0
        self.pipeline: Gst.Pipeline | None = None
        self.aguardando_keyframe = True
        # O appsink chama entregar() na thread de streaming; criar/derrubar o pipeline
        # acontece no main loop.
        self.trava = threading.Lock()

    def iniciar(self) -> None:
        pipeline = Gst.parse_launch(descricao_pipeline(self.destino))
        if not isinstance(pipeline, Gst.Pipeline):
            raise RuntimeError(f"{self.destino.nome}: parse_launch não criou pipeline")
        for nome in ("video", "audio"):
            appsrc = pipeline.get_by_name(nome)
            if appsrc is None:
                raise RuntimeError(f"{self.destino.nome}: appsrc {nome} ausente")
            appsrc.set_property("max-time", FILA_DESTINO_MAX_NS)
            appsrc.set_property("max-bytes", 0)
            appsrc.set_property("leaky-type", APPSRC_LEAKY_DOWNSTREAM)
            # Repassa o segmento de cada amostra: o x264enc desloca o vídeo em 1000 h e só
            # o segmento leva vídeo e áudio ao mesmo running time no mux do destino.
            appsrc.set_property("handle-segment-change", True)
        bus = pipeline.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._ao_receber_mensagem)
        with self.trava:
            self.pipeline = pipeline
            self.aguardando_keyframe = True
            self._mudar_estado("conectando")
        if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            self._falhar("pipeline do destino recusou PLAYING")
            return
        self.pedir_keyframe()
        GLib.timeout_add(INTERVALO_VIGIA_CONEXAO_MS, self._vigiar_conexao, pipeline)

    def _vigiar_conexao(self, pipeline: Gst.Pipeline) -> bool:
        """Só declara 'transmitindo' quando o sink prova que a conexão está viva."""
        if pipeline is not self.pipeline or self.estado != "conectando":
            return False
        if self._conexao_viva(pipeline):
            with self.trava:
                self._mudar_estado("transmitindo")
            return False
        return True

    def _conexao_viva(self, pipeline: Gst.Pipeline) -> bool:
        campo = CAMPO_STATS_CONEXAO.get(self.destino.protocolo)
        sink = pipeline.get_by_name("sink")
        if campo is None or sink is None:
            return self.contadores.enviados["video"] > 0
        ok, valor = sink.get_property("stats").get_uint64(campo)
        return ok and valor > 0

    def entregar(self, tipo: TipoAmostra, amostra: Gst.Sample) -> None:
        with self.trava:
            if self.pipeline is None or self.estado not in ("conectando", "transmitindo"):
                self.contadores.descartados_sem_conexao += 1
                return
            if not self._pode_enviar(tipo, amostra):
                self.contadores.descartados_ate_keyframe += 1
                return
            appsrc = self.pipeline.get_by_name(tipo)
            if appsrc is None:
                return
            # O resultado é ignorado de propósito: a falha chega pelo bus do destino.
            appsrc.emit("push-sample", amostra)
            self.contadores.enviados[tipo] += 1

    def _pode_enviar(self, tipo: TipoAmostra, amostra: Gst.Sample) -> bool:
        # Após (re)conectar, nada sai até o primeiro keyframe de vídeo; o áudio espera junto.
        if not self.aguardando_keyframe:
            return True
        if tipo == "audio":
            return False
        buffer = amostra.get_buffer()
        if buffer is None or buffer.has_flags(Gst.BufferFlags.DELTA_UNIT):
            return False
        self.aguardando_keyframe = False
        return True

    def finalizar(self) -> None:
        with self.trava:
            pipeline = self.pipeline
            if pipeline is None or self.estado not in ("conectando", "transmitindo"):
                self._encerrar_sem_pipeline()
                return
            self._mudar_estado("encerrando")
        for nome in ("video", "audio"):
            appsrc = pipeline.get_by_name(nome)
            if appsrc is not None:
                appsrc.emit("end-of-stream")

    def _encerrar_sem_pipeline(self) -> None:
        self._mudar_estado("encerrado")
        GLib.idle_add(self._notificar_encerramento)

    def _notificar_encerramento(self) -> bool:
        self.ao_encerrar(self.destino.nome)
        return False

    def _ao_receber_mensagem(self, _bus: Gst.Bus, mensagem: Gst.Message) -> None:
        if mensagem.type == Gst.MessageType.ERROR:
            erro, _debug = mensagem.parse_error()
            self._falhar(f"{mensagem.src.get_name()}: {erro.message}")
        elif mensagem.type == Gst.MessageType.EOS:
            self._derrubar_pipeline()
            with self.trava:
                self._mudar_estado("encerrado")
            self.ao_encerrar(self.destino.nome)

    def _falhar(self, motivo: str) -> None:
        self._derrubar_pipeline()
        with self.trava:
            if self.estado in ("encerrando", "encerrado"):
                self._encerrar_sem_pipeline()
                return
            self.tentativa += 1
            self.contadores.falhas += 1
            espera = proximo_backoff_s(self.tentativa, random.random())
            self._mudar_estado("reconectando", motivo=motivo, espera_s=round(espera, 2))
        GLib.timeout_add(int(espera * 1000), self._tentar_reconectar)

    def _tentar_reconectar(self) -> bool:
        if self.estado == "reconectando":
            self.iniciar()
        return False

    def _derrubar_pipeline(self) -> None:
        with self.trava:
            pipeline, self.pipeline = self.pipeline, None
        if pipeline is not None:
            pipeline.get_bus().remove_signal_watch()
            pipeline.set_state(Gst.State.NULL)

    def _mudar_estado(self, estado: Estado, **campos: object) -> None:
        self.estado = estado
        nivel = "WARN" if estado == "reconectando" else "INFO"
        self.logger.emitir(nivel, "destination_state", destino=self.destino.nome,
                           estado=estado, tentativa=self.tentativa, **campos)
