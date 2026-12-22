"""Validação de URIs, redação fail-closed de segredos e montagem segura de destinos.

Módulo puro (sem dependência de PyGObject/GStreamer) para permitir testes de
unidade locais e no CI antes do container.
"""
from __future__ import annotations

import re
from typing import Final, Literal

Protocolo = Literal["rtmp", "srt", "arquivo"]

FILA_SRT_PADRAO_NS: Final[int] = 3_000_000_000

# Apenas chaves conhecidas da URI SRT podem aparecer em mensagens de erro.
# Evita vazar segredos se um operador digitar uma passphrase sem '=' na query.
CHAVES_QUERY_SRT_CONHECIDAS: Final[frozenset[str]] = frozenset({
    "conntimeo",
    "drifttracer",
    "enforced_encryption",
    "fc",
    "iptos",
    "ipttl",
    "kmpreannounce",
    "kmrefreshrate",
    "latency",
    "linger",
    "localaddress",
    "localport",
    "lossmaxttl",
    "maxbw",
    "messageapi",
    "minversion",
    "mode",
    "mss",
    "nakreport",
    "oheadbw",
    "packetfilter",
    "passphrase",
    "payloadsize",
    "pbkeylen",
    "peeridletimeo",
    "peerlatency",
    "poll-timeout",
    "rcvbuf",
    "rcvlatency",
    "rcvsyn",
    "retransmitalgo",
    "sndbuf",
    "snddropdelay",
    "sndsyn",
    "streamid",
    "tlpktdrop",
    "transtype",
    "tsbpdmode",
})

_RE_SRT_SEGREDO = re.compile(r"(?i)\b(passphrase|streamid)=([^&\s\"']+)")
_RE_USERINFO = re.compile(r"(://)([^/@\s\"']+)@")
_RE_RTMP_CHAVE = re.compile(r"(?i)(rtmps?://[^/\s\"']+/[^/\s\"']+/)([^\s\"']+)")


def validar_uri_srt(uri: str) -> str:
    """Valida URI SRT contra query sem '=' (segfault no gst-plugins-bad) e '#'."""
    if not uri.startswith("srt://"):
        raise ValueError("URI SRT deve começar com srt://")
    if any(ch in uri for ch in ('"', "'", "\n", "\r", " ")):
        raise ValueError("URI SRT contém caracteres inválidos para o pipeline")
    if "#" in uri:
        raise ValueError("URI SRT não pode conter fragmento '#'")

    _, separador, query = uri.partition("?")
    if not separador:
        return uri

    for parametro in query.split("&"):
        if not parametro:
            continue
        if "=" not in parametro:
            nome = parametro.lower()
            identificador = nome if nome in CHAVES_QUERY_SRT_CONHECIDAS else "chave desconhecida (redigida)"
            raise ValueError(f"URI SRT inválida: parâmetro '{identificador}' sem '='")
    return uri


def validar_endereco_rtmp(endereco: str) -> str:
    """Valida URL RTMP/RTMPS básica contra injeção em descrições de pipeline."""
    if not (endereco.startswith("rtmp://") or endereco.startswith("rtmps://")):
        raise ValueError("URI RTMP deve começar com rtmp:// ou rtmps://")
    if any(ch in endereco for ch in ('"', "'", "\n", "\r", " ")):
        raise ValueError("URI RTMP contém caracteres inválidos para o pipeline")
    return endereco


def redigir_segredos(texto: str) -> str:
    """Remove stream keys RTMP, passphrases/streamid SRT e credenciais de URL."""
    limpo = _RE_USERINFO.sub(r"\1[REDACTED]@", texto)
    limpo = _RE_SRT_SEGREDO.sub(r"\1=[REDACTED]", limpo)
    limpo = _RE_RTMP_CHAVE.sub(r"\1[REDACTED]", limpo)
    return limpo


def montar_descricao_pipeline(
    protocolo: Protocolo,
    endereco: str,
    fila_srt_ns: int = FILA_SRT_PADRAO_NS,
) -> str:
    """Monta descrição segura do pipeline de destino (sem spin de srtsink)."""
    fontes = (
        "appsrc name=video format=time is-live=true ! h264parse ! mux.{pad_video} "
        "appsrc name=audio format=time is-live=true ! aacparse ! mux.{pad_audio} "
    )
    if protocolo == "rtmp":
        url_rtmp = validar_endereco_rtmp(endereco)
        saida = f'flvmux name=mux streamable=true ! rtmp2sink name=sink sync=false location="{url_rtmp}"'
        return fontes.format(pad_video="video", pad_audio="audio") + saida

    if protocolo == "srt":
        uri_srt = validar_uri_srt(endereco)
        fila = (
            "queue name=fila_srt max-size-buffers=0 max-size-bytes=0 "
            f"max-size-time={fila_srt_ns} leaky=downstream"
        )
        # wait-for-connection=true evita spin 100% CPU em caller offline (GStreamer >= 1.24).
        sink = f'srtsink name=sink sync=false wait-for-connection=true uri="{uri_srt}"'
        saida = f"mpegtsmux name=mux alignment=7 ! {fila} ! {sink}"
        return fontes.format(pad_video="sink_256", pad_audio="sink_257") + saida

    if any(ch in endereco for ch in ('"', "'", "\n", "\r")):
        raise ValueError("caminho de arquivo contém caracteres inválidos")
    saida = f'mpegtsmux name=mux alignment=7 ! filesink name=sink sync=false location="{endereco}"'
    return fontes.format(pad_video="sink_256", pad_audio="sink_257") + saida
