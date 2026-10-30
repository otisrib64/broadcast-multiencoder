#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from typing import Final, cast

import numpy as np
from numpy.typing import NDArray

FFMPEG_TIMEOUT_SECONDS: Final[float] = 180.0
FFPROBE_TIMEOUT_SECONDS: Final[float] = 30.0
VIDEO_WIDTH: Final[int] = 64
VIDEO_HEIGHT: Final[int] = 36
FLASH_LUMA_MINIMA: Final[float] = 220.0
BIP_FREQUENCIA_HZ: Final[float] = 3_000.0
SAMPLE_RATE: Final[int] = 48_000
JANELA_BIP_MS: Final[float] = 1.0
AMPLITUDE_BIP_MINIMA: Final[float] = 0.04
PTS_RE: Final[re.Pattern[str]] = re.compile(
    r"\bn:\s*(\d+).*?\bpts_time:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)"
)


class ErroMidia(Exception):
    pass


@dataclass(frozen=True)
class ParSync:
    flash_segundos: float
    bip_segundos: float

    @property
    def offset_ms(self) -> float:
        return (self.bip_segundos - self.flash_segundos) * 1_000.0


@dataclass(frozen=True)
class ResultadoSync:
    pares: tuple[ParSync, ...]
    flashes_sem_bip: tuple[float, ...]
    bips_sem_flash: tuple[float, ...]
    periodo_frame_ms: float
    field_order: str

    @property
    def offsets_ms(self) -> tuple[float, ...]:
        return tuple(par.offset_ms for par in self.pares)

    @property
    def ok(self) -> bool:
        return (
            bool(self.pares)
            and not self.flashes_sem_bip
            and not self.bips_sem_flash
            and all(abs(offset) < self.periodo_frame_ms for offset in self.offsets_ms)
        )


@dataclass(frozen=True)
class VideoDecodificado:
    medias_luma: NDArray[np.float64]
    pts_segundos: tuple[float, ...]


@dataclass(frozen=True)
class AudioDecodificado:
    amostras: NDArray[np.float32]
    pts_inicial_segundos: float


@dataclass(frozen=True)
class MetadadosVideo:
    r_frame_rate: str
    field_order: str


def agrupar_indices(
    indices: Sequence[int],
    distancia_maxima: int = 1,
) -> tuple[tuple[int, ...], ...]:
    if not indices:
        return ()
    grupos: list[list[int]] = [[indices[0]]]
    for indice in indices[1:]:
        if indice - grupos[-1][-1] <= distancia_maxima:
            grupos[-1].append(indice)
        else:
            grupos.append([indice])
    return tuple(tuple(grupo) for grupo in grupos)


def detectar_flashes(
    medias_luma: Sequence[float],
    pts_segundos: Sequence[float],
    limiar: float = FLASH_LUMA_MINIMA,
) -> tuple[float, ...]:
    if len(medias_luma) != len(pts_segundos):
        raise ValueError("lumas e PTS devem ter a mesma quantidade")
    indices = [indice for indice, media in enumerate(medias_luma) if media >= limiar]
    return tuple(pts_segundos[grupo[0]] for grupo in agrupar_indices(indices))


def amplitudes_goertzel(
    amostras: NDArray[np.float32],
    sample_rate: int = SAMPLE_RATE,
    frequencia_hz: float = BIP_FREQUENCIA_HZ,
    janela_ms: float = JANELA_BIP_MS,
) -> NDArray[np.float64]:
    tamanho = round(sample_rate * janela_ms / 1_000.0)
    quantidade = amostras.size // tamanho
    if quantidade == 0:
        return np.empty(0, dtype=np.float64)
    janelas = amostras[: quantidade * tamanho].reshape(quantidade, tamanho).astype(np.float64)
    janelas -= janelas.mean(axis=1, keepdims=True)
    janela = np.hanning(tamanho)
    indices = np.arange(tamanho, dtype=np.float64)
    kernel = np.exp(-2j * math.pi * frequencia_hz * indices / sample_rate)
    return 2.0 * np.abs((janelas * janela) @ kernel) / janela.sum()


def detectar_onsets_bip(
    amostras: NDArray[np.float32],
    pts_inicial_segundos: float,
    sample_rate: int = SAMPLE_RATE,
) -> tuple[float, ...]:
    amplitudes = amplitudes_goertzel(amostras, sample_rate)
    if amplitudes.size == 0:
        return ()
    piso = float(np.median(amplitudes))
    limiar = max(AMPLITUDE_BIP_MINIMA, piso * 4.0)
    ativos = np.flatnonzero(amplitudes >= limiar).tolist()
    grupos = (grupo for grupo in agrupar_indices(ativos, distancia_maxima=2) if len(grupo) >= 5)
    janela_segundos = JANELA_BIP_MS / 1_000.0
    return tuple(pts_inicial_segundos + grupo[0] * janela_segundos for grupo in grupos)


def parear_eventos(
    flashes_segundos: Sequence[float],
    bips_segundos: Sequence[float],
    periodo_frame_ms: float,
    field_order: str = "progressive",
) -> ResultadoSync:
    disponiveis = set(range(len(bips_segundos)))
    pares: list[ParSync] = []
    sem_bip: list[float] = []
    for flash in flashes_segundos:
        if not disponiveis:
            sem_bip.append(flash)
            continue
        indice = min(disponiveis, key=lambda item: abs(bips_segundos[item] - flash))
        disponiveis.remove(indice)
        pares.append(ParSync(flash, bips_segundos[indice]))
    return ResultadoSync(
        tuple(pares),
        tuple(sem_bip),
        tuple(bips_segundos[indice] for indice in sorted(disponiveis)),
        periodo_frame_ms,
        field_order,
    )


def executar(
    comando: Sequence[str],
    timeout: float,
    operacao: str,
) -> subprocess.CompletedProcess[bytes]:
    try:
        processo = subprocess.run(
            comando,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as error:
        raise ErroMidia(f"{operacao}: executável não encontrado: {comando[0]}") from error
    except subprocess.TimeoutExpired as error:
        raise ErroMidia(f"{operacao}: timeout após {timeout:.0f}s") from error
    if processo.returncode != 0:
        detalhe = processo.stderr.decode("utf-8", errors="replace").strip()
        raise ErroMidia(f"{operacao}: {detalhe or f'código {processo.returncode}'}")
    return processo


def extrair_pts(stderr: bytes, operacao: str) -> tuple[float, ...]:
    texto = stderr.decode("utf-8", errors="replace")
    por_indice = {int(indice): float(pts) for indice, pts in PTS_RE.findall(texto)}
    if not por_indice:
        raise ErroMidia(f"{operacao}: showinfo não produziu PTS")
    return tuple(por_indice[indice] for indice in sorted(por_indice))


ORDENS_ENTRELACADAS: Final[frozenset[str]] = frozenset({"tt", "bb", "tb", "bt"})


def decodificar_video(caminho: Path, separar_campos: bool = False) -> VideoDecodificado:
    comando = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "info",
        "-i",
        str(caminho),
        "-map",
        "0:v:0",
        "-vf",
        # Em vídeo entrelaçado, mede por campo: o flash é localizado com resolução de
        # 1 campo e não depende da fase campo/quadro da fonte.
        ("separatefields," if separar_campos else "")
        + f"scale={VIDEO_WIDTH}:{VIDEO_HEIGHT},format=gray,showinfo",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "gray",
        "-",
    ]
    processo = executar(comando, FFMPEG_TIMEOUT_SECONDS, "decodificar vídeo")
    tamanho_frame = VIDEO_WIDTH * VIDEO_HEIGHT
    if not processo.stdout or len(processo.stdout) % tamanho_frame != 0:
        raise ErroMidia("decodificar vídeo: saída vazia ou com frame incompleto")
    frames = np.frombuffer(processo.stdout, dtype=np.uint8).reshape(-1, tamanho_frame)
    pts = extrair_pts(processo.stderr, "decodificar vídeo")
    # O showinfo pode não registrar o último frame liberado no flush; até 2 frames de
    # diferença no fim são truncados, mais que isso indica decodificação inconsistente.
    if abs(frames.shape[0] - len(pts)) > 2:
        raise ErroMidia(
            f"decodificar vídeo: {frames.shape[0]} frames para {len(pts)} timestamps"
        )
    quantidade = min(frames.shape[0], len(pts))
    frames, pts = frames[:quantidade], pts[:quantidade]
    return VideoDecodificado(frames.mean(axis=1), pts)


def decodificar_audio(caminho: Path) -> AudioDecodificado:
    comando = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "info",
        "-i",
        str(caminho),
        "-map",
        "0:a:0",
        "-af",
        "pan=mono|c0=c0,ashowinfo",
        "-ar",
        str(SAMPLE_RATE),
        "-ac",
        "1",
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-",
    ]
    processo = executar(comando, FFMPEG_TIMEOUT_SECONDS, "decodificar áudio")
    if not processo.stdout or len(processo.stdout) % np.dtype("<f4").itemsize != 0:
        raise ErroMidia("decodificar áudio: saída PCM vazia ou incompleta")
    pts = extrair_pts(processo.stderr, "decodificar áudio")
    amostras = np.frombuffer(processo.stdout, dtype="<f4")
    return AudioDecodificado(amostras, pts[0])


def exigir_objeto(valor: object, contexto: str) -> Mapping[str, object]:
    if not isinstance(valor, dict):
        raise ErroMidia(f"{contexto}: esperado objeto JSON")
    return cast(Mapping[str, object], valor)


def sondar_video(caminho: Path) -> MetadadosVideo:
    comando = [
        "ffprobe",
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=r_frame_rate,field_order",
        "-of",
        "json",
        str(caminho),
    ]
    processo = executar(comando, FFPROBE_TIMEOUT_SECONDS, "sondar vídeo")
    try:
        valor: object = json.loads(processo.stdout)
    except json.JSONDecodeError as error:
        raise ErroMidia(f"sondar vídeo: JSON inválido: {error}") from error
    raiz = exigir_objeto(valor, "ffprobe")
    streams = raiz.get("streams")
    if not isinstance(streams, list) or not streams:
        raise ErroMidia("sondar vídeo: stream de vídeo ausente")
    stream = exigir_objeto(streams[0], "ffprobe.streams[0]")
    taxa = stream.get("r_frame_rate")
    field_order = stream.get("field_order", "unknown")
    if not isinstance(taxa, str) or not isinstance(field_order, str):
        raise ErroMidia("sondar vídeo: r_frame_rate/field_order inválidos")
    return MetadadosVideo(taxa, field_order)


def calcular_periodo_frame_ms(
    pts_segundos: Sequence[float],
    r_frame_rate: str,
) -> float:
    diferencas = np.diff(np.asarray(pts_segundos, dtype=np.float64))
    positivas = diferencas[diferencas > 0]
    if positivas.size:
        return float(np.median(positivas) * 1_000.0)
    try:
        taxa = Fraction(r_frame_rate)
    except (ValueError, ZeroDivisionError) as error:
        raise ErroMidia(f"taxa de quadros inválida: {r_frame_rate}") from error
    if taxa <= 0:
        raise ErroMidia(f"taxa de quadros inválida: {r_frame_rate}")
    return float(1_000 / taxa)


def criar_relatorio(resultado: ResultadoSync) -> dict[str, object]:
    offsets = resultado.offsets_ms
    estatisticas: dict[str, float] | None = None
    if offsets:
        estatisticas = {
            "min_ms": min(offsets),
            "media_ms": sum(offsets) / len(offsets),
            "max_ms": max(offsets),
        }
    return {
        "ok": resultado.ok,
        "criterio": "abs(offset) < 1 frame",
        "periodo_frame_ms": resultado.periodo_frame_ms,
        "field_order": resultado.field_order,
        "pares": [
            {
                "flash_s": par.flash_segundos,
                "bip_s": par.bip_segundos,
                "offset_ms": par.offset_ms,
                "offset_frames": par.offset_ms / resultado.periodo_frame_ms,
            }
            for par in resultado.pares
        ],
        "estatisticas": estatisticas,
        "flashes_sem_bip_s": list(resultado.flashes_sem_bip),
        "bips_sem_flash_s": list(resultado.bips_sem_flash),
    }


def formatar_resultado(resultado: ResultadoSync) -> str:
    offsets = resultado.offsets_ms
    linhas = [
        f"Sync A/V: {'OK' if resultado.ok else 'FALHA'}",
        f"Período de frame: {resultado.periodo_frame_ms:.3f} ms ({resultado.field_order})",
        f"Pares encontrados: {len(resultado.pares)}",
    ]
    if offsets:
        media = sum(offsets) / len(offsets)
        linhas.append(
            f"Offset áudio-vídeo: min={min(offsets):+.3f} ms "
            f"médio={media:+.3f} ms máx={max(offsets):+.3f} ms"
        )
        linhas.append(
            "Offsets em frames: "
            + ", ".join(f"{offset / resultado.periodo_frame_ms:+.3f}" for offset in offsets)
        )
    if resultado.flashes_sem_bip:
        linhas.append(f"Flashes sem bip: {len(resultado.flashes_sem_bip)}")
    if resultado.bips_sem_flash:
        linhas.append(f"Bips sem flash: {len(resultado.bips_sem_flash)}")
    return "\n".join(linhas)


def criar_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Mede o offset dos marcadores de sync A/V")
    parser.add_argument("arquivo_de_midia", type=Path)
    parser.add_argument("--json", type=Path, dest="saida_json")
    return parser


def executar_medicao(caminho: Path) -> ResultadoSync:
    metadados = sondar_video(caminho)
    entrelacado = metadados.field_order in ORDENS_ENTRELACADAS
    video = decodificar_video(caminho, separar_campos=entrelacado)
    audio = decodificar_audio(caminho)
    flashes = detectar_flashes(video.medias_luma, video.pts_segundos)
    bips = detectar_onsets_bip(audio.amostras, audio.pts_inicial_segundos)
    periodo = calcular_periodo_frame_ms(video.pts_segundos, metadados.r_frame_rate)
    if entrelacado:
        periodo *= 2  # os PTS medidos são de campos; o critério continua sendo 1 quadro
    return parear_eventos(flashes, bips, periodo, metadados.field_order)


def gravar_json(caminho: Path, relatorio: Mapping[str, object]) -> None:
    try:
        caminho.parent.mkdir(parents=True, exist_ok=True)
        caminho.write_text(
            f"{json.dumps(relatorio, ensure_ascii=False, indent=2)}\n",
            encoding="utf-8",
        )
    except OSError as error:
        raise ErroMidia(f"gravar relatório {caminho}: {error}") from error


def main() -> int:
    argumentos = criar_parser().parse_args()
    try:
        resultado = executar_medicao(argumentos.arquivo_de_midia)
        print(formatar_resultado(resultado))
        if argumentos.saida_json is not None:
            gravar_json(argumentos.saida_json, criar_relatorio(resultado))
        return 0 if resultado.ok else 1
    except (ErroMidia, OSError, ValueError) as error:
        print(f"erro: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
