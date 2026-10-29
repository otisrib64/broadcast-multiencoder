#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Final, Literal, cast

import numpy as np
from numpy.typing import NDArray

FFPROBE_TIMEOUT_SECONDS: Final[float] = 30.0
FFMPEG_TIMEOUT_SECONDS: Final[float] = 120.0
DESCARTE_INICIAL_SECONDS: Final[float] = 0.5
DURACAO_ANALISE_SECONDS: Final[float] = 4.0
MINIMO_ANALISE_SECONDS: Final[float] = 0.25
PREENCHIMENTO_FFT: Final[int] = 4
PISO_DBFS: Final[float] = -200.0

Problema = Literal["troca", "soma indevida", "perda", "ganho fora"]


class ErroEntrada(Exception):
    pass


class ErroMidia(Exception):
    pass


@dataclass(frozen=True)
class ContribuicaoEsperada:
    freq_hz: int
    ganho_db: float


@dataclass(frozen=True)
class CanalEsperado:
    nome: str
    contribuicoes: tuple[ContribuicaoEsperada, ...]


@dataclass(frozen=True)
class FaixaEsperada:
    indice: int
    canais: tuple[CanalEsperado, ...]


@dataclass(frozen=True)
class Expected:
    faixas: tuple[FaixaEsperada, ...]


@dataclass(frozen=True)
class FaixaMidia:
    indice_audio: int
    indice_stream: int
    codec: str
    canais: int
    sample_rate: int


@dataclass(frozen=True)
class AmostrasFaixa:
    indice: int
    codec: str
    sample_rate: int
    valores: NDArray[np.float32]


@dataclass(frozen=True)
class NivelFrequencia:
    freq_hz: int
    nivel_dbfs: float


@dataclass(frozen=True)
class MedicaoCanal:
    faixa_indice: int
    canal_indice: int
    nome: str
    contribuicoes: tuple[ContribuicaoEsperada, ...]
    niveis: tuple[NivelFrequencia, ...]
    tolerancia_db: float


@dataclass(frozen=True)
class ResultadoCanal:
    faixa_indice: int
    canal_indice: int
    nome: str
    niveis: tuple[NivelFrequencia, ...]
    problemas: tuple[Problema, ...]

    @property
    def ok(self) -> bool:
        return not self.problemas

    @property
    def veredito(self) -> str:
        return "OK" if self.ok else ", ".join(self.problemas)


def exigir_objeto(valor: object, contexto: str) -> Mapping[str, object]:
    if not isinstance(valor, dict):
        raise ErroEntrada(f"{contexto}: esperado objeto JSON")
    return cast(Mapping[str, object], valor)


def exigir_lista(valor: object, contexto: str) -> Sequence[object]:
    if not isinstance(valor, list):
        raise ErroEntrada(f"{contexto}: esperada lista JSON")
    return cast(Sequence[object], valor)


def exigir_texto(valor: object, contexto: str) -> str:
    if not isinstance(valor, str) or not valor:
        raise ErroEntrada(f"{contexto}: esperado texto não vazio")
    return valor


def exigir_inteiro(valor: object, contexto: str) -> int:
    if isinstance(valor, bool) or not isinstance(valor, int):
        raise ErroEntrada(f"{contexto}: esperado número inteiro")
    return valor


def exigir_numero(valor: object, contexto: str) -> float:
    if isinstance(valor, bool) or not isinstance(valor, (int, float)):
        raise ErroEntrada(f"{contexto}: esperado número")
    numero = float(valor)
    if not math.isfinite(numero):
        raise ErroEntrada(f"{contexto}: esperado número finito")
    return numero


def ler_campo(objeto: Mapping[str, object], campo: str, contexto: str) -> object:
    if campo not in objeto:
        raise ErroEntrada(f"{contexto}: campo ausente: {campo}")
    return objeto[campo]


def parsear_contribuicao(valor: object, contexto: str) -> ContribuicaoEsperada:
    objeto = exigir_objeto(valor, contexto)
    frequencia = exigir_inteiro(ler_campo(objeto, "freq_hz", contexto), f"{contexto}.freq_hz")
    ganho = exigir_numero(ler_campo(objeto, "ganho_db", contexto), f"{contexto}.ganho_db")
    if frequencia <= 0:
        raise ErroEntrada(f"{contexto}.freq_hz: deve ser maior que zero")
    return ContribuicaoEsperada(frequencia, ganho)


def parsear_canal(valor: object, contexto: str) -> CanalEsperado:
    objeto = exigir_objeto(valor, contexto)
    nome = exigir_texto(ler_campo(objeto, "nome", contexto), f"{contexto}.nome")
    valores = exigir_lista(ler_campo(objeto, "contribuicoes", contexto), f"{contexto}.contribuicoes")
    contribuicoes = tuple(
        parsear_contribuicao(item, f"{contexto}.contribuicoes[{indice}]")
        for indice, item in enumerate(valores)
    )
    if not contribuicoes:
        raise ErroEntrada(f"{contexto}.contribuicoes: deve conter ao menos um tom")
    return CanalEsperado(nome, contribuicoes)


def parsear_faixa(valor: object, contexto: str) -> FaixaEsperada:
    objeto = exigir_objeto(valor, contexto)
    indice = exigir_inteiro(ler_campo(objeto, "indice", contexto), f"{contexto}.indice")
    valores = exigir_lista(ler_campo(objeto, "canais", contexto), f"{contexto}.canais")
    canais = tuple(parsear_canal(item, f"{contexto}.canais[{i}]") for i, item in enumerate(valores))
    if indice < 0 or not canais:
        raise ErroEntrada(f"{contexto}: índice deve ser não negativo e canais não pode ser vazio")
    return FaixaEsperada(indice, canais)


def parsear_expected(valor: object) -> Expected:
    raiz = exigir_objeto(valor, "expected.json")
    valores = exigir_lista(ler_campo(raiz, "faixas", "expected.json"), "expected.json.faixas")
    faixas = tuple(parsear_faixa(item, f"faixas[{i}]") for i, item in enumerate(valores))
    indices = tuple(faixa.indice for faixa in faixas)
    if not faixas:
        raise ErroEntrada("expected.json.faixas: não pode ser vazio")
    if len(set(indices)) != len(indices):
        raise ErroEntrada("expected.json.faixas: índices duplicados")
    return Expected(faixas)


def carregar_expected(caminho: Path) -> Expected:
    try:
        conteudo = caminho.read_text(encoding="utf-8")
        valor: object = json.loads(conteudo)
    except OSError as error:
        raise ErroEntrada(f"ler expected.json {caminho}: {error}") from error
    except json.JSONDecodeError as error:
        raise ErroEntrada(f"parsear expected.json {caminho}: {error}") from error
    return parsear_expected(valor)


def executar_ffprobe(caminho: Path) -> object:
    comando = ["ffprobe", "-v", "error", "-show_streams", "-of", "json", str(caminho)]
    try:
        processo = subprocess.run(
            comando,
            capture_output=True,
            text=True,
            timeout=FFPROBE_TIMEOUT_SECONDS,
            check=False,
        )
    except FileNotFoundError as error:
        raise ErroMidia("sondar mídia: ffprobe não encontrado") from error
    except subprocess.TimeoutExpired as error:
        raise ErroMidia(f"sondar mídia: timeout após {FFPROBE_TIMEOUT_SECONDS:.0f}s") from error
    if processo.returncode != 0:
        detalhe = processo.stderr.strip() or f"código {processo.returncode}"
        raise ErroMidia(f"sondar mídia: {detalhe}")
    try:
        resultado: object = json.loads(processo.stdout)
    except json.JSONDecodeError as error:
        raise ErroMidia(f"sondar mídia: resposta JSON inválida: {error}") from error
    return resultado


def parsear_sample_rate(valor: object, contexto: str) -> int:
    if isinstance(valor, int) and not isinstance(valor, bool):
        sample_rate = valor
    elif isinstance(valor, str) and valor.isdigit():
        sample_rate = int(valor)
    else:
        raise ErroMidia(f"{contexto}: sample_rate ausente ou inválido")
    if sample_rate <= 0:
        raise ErroMidia(f"{contexto}: sample_rate deve ser maior que zero")
    return sample_rate


def listar_faixas_audio(valor: object) -> tuple[FaixaMidia, ...]:
    raiz = exigir_objeto(valor, "ffprobe")
    streams = exigir_lista(ler_campo(raiz, "streams", "ffprobe"), "ffprobe.streams")
    faixas: list[FaixaMidia] = []
    for stream_bruto in streams:
        stream = exigir_objeto(stream_bruto, "ffprobe.stream")
        if stream.get("codec_type") != "audio":
            continue
        contexto = f"ffprobe faixa de áudio {len(faixas)}"
        faixas.append(parsear_faixa_midia(stream, len(faixas), contexto))
    return tuple(faixas)


def parsear_faixa_midia(
    stream: Mapping[str, object],
    indice_audio: int,
    contexto: str,
) -> FaixaMidia:
    indice_stream = exigir_inteiro(ler_campo(stream, "index", contexto), f"{contexto}.index")
    codec = exigir_texto(ler_campo(stream, "codec_name", contexto), f"{contexto}.codec_name")
    canais = exigir_inteiro(ler_campo(stream, "channels", contexto), f"{contexto}.channels")
    sample_rate = parsear_sample_rate(stream.get("sample_rate"), contexto)
    if canais <= 0:
        raise ErroMidia(f"{contexto}: channels deve ser maior que zero")
    return FaixaMidia(indice_audio, indice_stream, codec, canais, sample_rate)


def validar_topologia(
    faixas_midia: Sequence[FaixaMidia],
    expected: Expected,
) -> tuple[str, ...]:
    problemas: list[str] = []
    if len(faixas_midia) != len(expected.faixas):
        problemas.append(
            f"quantidade de faixas: esperada {len(expected.faixas)}, encontrada {len(faixas_midia)}"
        )
    for faixa in expected.faixas:
        if faixa.indice >= len(faixas_midia):
            problemas.append(f"faixa {faixa.indice}: ausente")
            continue
        encontrados = faixas_midia[faixa.indice].canais
        if encontrados != len(faixa.canais):
            problemas.append(
                f"faixa {faixa.indice}: esperados {len(faixa.canais)} canais, encontrados {encontrados}"
            )
    return tuple(problemas)


def decodificar_faixa(caminho: Path, faixa: FaixaMidia) -> AmostrasFaixa:
    comando = [
        "ffmpeg",
        "-nostdin",
        "-v",
        "error",
        "-i",
        str(caminho),
        "-map",
        f"0:a:{faixa.indice_audio}",
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-ac",
        str(faixa.canais),
        "-",
    ]
    try:
        processo = subprocess.run(
            comando,
            capture_output=True,
            timeout=FFMPEG_TIMEOUT_SECONDS,
            check=False,
        )
    except FileNotFoundError as error:
        raise ErroMidia(f"decodificar faixa {faixa.indice_audio}: ffmpeg não encontrado") from error
    except subprocess.TimeoutExpired as error:
        raise ErroMidia(
            f"decodificar faixa {faixa.indice_audio}: timeout após {FFMPEG_TIMEOUT_SECONDS:.0f}s"
        ) from error
    if processo.returncode != 0:
        detalhe = processo.stderr.decode("utf-8", errors="replace").strip()
        raise ErroMidia(f"decodificar faixa {faixa.indice_audio}: {detalhe}")
    return bytes_para_amostras(processo.stdout, faixa)


def bytes_para_amostras(conteudo: bytes, faixa: FaixaMidia) -> AmostrasFaixa:
    bytes_por_quadro = np.dtype("<f4").itemsize * faixa.canais
    if not conteudo or len(conteudo) % bytes_por_quadro != 0:
        raise ErroMidia(
            f"decodificar faixa {faixa.indice_audio}: saída PCM vazia ou com quadro incompleto"
        )
    valores = np.frombuffer(conteudo, dtype="<f4").reshape(-1, faixa.canais)
    return AmostrasFaixa(faixa.indice_audio, faixa.codec, faixa.sample_rate, valores)


def frequencias_identificacao(expected: Expected) -> tuple[int, ...]:
    frequencias = {
        contribuicao.freq_hz
        for faixa in expected.faixas
        for canal in faixa.canais
        for contribuicao in canal.contribuicoes
    }
    return tuple(sorted(frequencias))


def selecionar_trecho_estavel(
    valores: NDArray[np.float32],
    sample_rate: int,
) -> NDArray[np.float32]:
    inicio = round(DESCARTE_INICIAL_SECONDS * sample_rate)
    quantidade = round(DURACAO_ANALISE_SECONDS * sample_rate)
    fim = min(valores.shape[0], inicio + quantidade)
    minimo = round(MINIMO_ANALISE_SECONDS * sample_rate)
    if fim - inicio < minimo:
        raise ErroMidia(
            f"analisar áudio: menos de {MINIMO_ANALISE_SECONDS:.2f}s após o descarte inicial"
        )
    return valores[inicio:fim]


def medir_niveis_frequencias(
    sinal: NDArray[np.float32],
    sample_rate: int,
    frequencias_hz: Sequence[int],
) -> tuple[NivelFrequencia, ...]:
    janela = np.hanning(sinal.size)
    tamanho_fft = sinal.size * PREENCHIMENTO_FFT
    espectro = np.fft.rfft(sinal * janela, n=tamanho_fft)
    amplitudes = 2.0 * np.abs(espectro) / janela.sum()
    bins_hz = np.fft.rfftfreq(tamanho_fft, d=1.0 / sample_rate)
    raio_hz = 2.0 * sample_rate / sinal.size
    return tuple(
        NivelFrequencia(frequencia, medir_bin(amplitudes, bins_hz, frequencia, raio_hz))
        for frequencia in frequencias_hz
    )


def medir_bin(
    amplitudes: NDArray[np.float64],
    bins_hz: NDArray[np.float64],
    frequencia_hz: int,
    raio_hz: float,
) -> float:
    candidatos = amplitudes[np.abs(bins_hz - frequencia_hz) <= raio_hz]
    amplitude = float(candidatos.max(initial=0.0))
    if amplitude <= 0.0:
        return PISO_DBFS
    return max(20.0 * math.log10(amplitude), PISO_DBFS)


def tolerancia_faixa(codec: str, tolerancia_configurada: float | None) -> float:
    if tolerancia_configurada is not None:
        return tolerancia_configurada
    return 1.0 if codec.casefold() == "aac" else 0.5


def medir_faixa(
    amostras: AmostrasFaixa,
    expected: FaixaEsperada,
    frequencias_hz: Sequence[int],
    tolerancia_db: float | None,
) -> tuple[MedicaoCanal, ...]:
    trecho = selecionar_trecho_estavel(amostras.valores, amostras.sample_rate)
    tolerancia = tolerancia_faixa(amostras.codec, tolerancia_db)
    return tuple(
        MedicaoCanal(
            expected.indice,
            indice,
            canal.nome,
            canal.contribuicoes,
            medir_niveis_frequencias(trecho[:, indice], amostras.sample_rate, frequencias_hz),
            tolerancia,
        )
        for indice, canal in enumerate(expected.canais)
    )


def mapa_niveis(medicao: MedicaoCanal) -> dict[int, float]:
    return {nivel.freq_hz: nivel.nivel_dbfs for nivel in medicao.niveis}


def enderecos_presentes(
    medicoes: Sequence[MedicaoCanal],
    vazamento_db: float,
) -> dict[int, set[tuple[int, int]]]:
    presentes: dict[int, set[tuple[int, int]]] = {}
    for medicao in medicoes:
        endereco = (medicao.faixa_indice, medicao.canal_indice)
        for nivel in medicao.niveis:
            if nivel.nivel_dbfs >= vazamento_db:
                presentes.setdefault(nivel.freq_hz, set()).add(endereco)
    return presentes


def classificar_medicao(
    medicao: MedicaoCanal,
    presentes: Mapping[int, set[tuple[int, int]]],
    vazamento_db: float,
) -> ResultadoCanal:
    niveis = mapa_niveis(medicao)
    esperados = {item.freq_hz: item.ganho_db for item in medicao.contribuicoes}
    detectados = {freq for freq, nivel in niveis.items() if nivel >= vazamento_db}
    ausentes = {freq for freq in esperados if niveis[freq] < vazamento_db}
    endereco = (medicao.faixa_indice, medicao.canal_indice)
    houve_troca = any(presentes.get(freq, set()) - {endereco} for freq in ausentes)

    problemas: list[Problema] = []
    if not detectados or (ausentes and not houve_troca):
        problemas.append("perda")
    if houve_troca:
        problemas.append("troca")
    if detectados - esperados.keys() and not houve_troca:
        problemas.append("soma indevida")
    if ganho_fora(medicao, niveis, vazamento_db):
        problemas.append("ganho fora")
    return ResultadoCanal(
        medicao.faixa_indice,
        medicao.canal_indice,
        medicao.nome,
        medicao.niveis,
        tuple(problemas),
    )


def ganho_fora(
    medicao: MedicaoCanal,
    niveis: Mapping[int, float],
    vazamento_db: float,
) -> bool:
    return any(
        niveis[item.freq_hz] >= vazamento_db
        and abs(niveis[item.freq_hz] - item.ganho_db) > medicao.tolerancia_db
        for item in medicao.contribuicoes
    )


def analisar_amostras(
    faixas: Sequence[AmostrasFaixa],
    expected: Expected,
    tolerancia_db: float | None = None,
    vazamento_db: float = -60.0,
) -> tuple[ResultadoCanal, ...]:
    por_indice = {faixa.indice: faixa for faixa in faixas}
    frequencias = frequencias_identificacao(expected)
    medicoes = tuple(
        medicao
        for faixa_esperada in expected.faixas
        for medicao in medir_faixa(
            por_indice[faixa_esperada.indice],
            faixa_esperada,
            frequencias,
            tolerancia_db,
        )
    )
    presentes = enderecos_presentes(medicoes, vazamento_db)
    return tuple(classificar_medicao(item, presentes, vazamento_db) for item in medicoes)


def formatar_detectados(resultado: ResultadoCanal, vazamento_db: float) -> tuple[str, str]:
    detectados = tuple(nivel for nivel in resultado.niveis if nivel.nivel_dbfs >= vazamento_db)
    if not detectados:
        return "—", "—"
    frequencias = ", ".join(f"{item.freq_hz} Hz" for item in detectados)
    niveis = ", ".join(f"{item.nivel_dbfs:.1f} dBFS" for item in detectados)
    return frequencias, niveis


def formatar_tabela(resultados: Sequence[ResultadoCanal], vazamento_db: float) -> str:
    cabecalhos = ("Faixa", "Canal", "Frequências detectadas", "Nível", "Veredito")
    linhas = []
    for resultado in resultados:
        frequencias, niveis = formatar_detectados(resultado, vazamento_db)
        linhas.append(
            (
                str(resultado.faixa_indice),
                resultado.nome,
                frequencias,
                niveis,
                resultado.veredito,
            )
        )
    larguras = tuple(
        max(len(cabecalhos[coluna]), *(len(linha[coluna]) for linha in linhas))
        for coluna in range(len(cabecalhos))
    )
    separador = "-+-".join("-" * largura for largura in larguras)
    cabecalho = " | ".join(texto.ljust(larguras[i]) for i, texto in enumerate(cabecalhos))
    corpo = [" | ".join(texto.ljust(larguras[i]) for i, texto in enumerate(linha)) for linha in linhas]
    return "\n".join((cabecalho, separador, *corpo))


def resultado_json(resultado: ResultadoCanal) -> dict[str, object]:
    return {
        "indice": resultado.canal_indice,
        "nome": resultado.nome,
        "frequencias": [
            {"freq_hz": item.freq_hz, "nivel_dbfs": round(item.nivel_dbfs, 3)}
            for item in resultado.niveis
        ],
        "veredito": resultado.veredito,
        "problemas": list(resultado.problemas),
    }


def criar_relatorio_json(
    arquivo: Path,
    faixas_midia: Sequence[FaixaMidia],
    resultados: Sequence[ResultadoCanal],
    problemas_estrutura: Sequence[str],
) -> dict[str, object]:
    faixas = [
        {
            "indice": faixa.indice_audio,
            "codec": faixa.codec,
            "canais": [
                resultado_json(resultado)
                for resultado in resultados
                if resultado.faixa_indice == faixa.indice_audio
            ],
        }
        for faixa in faixas_midia
    ]
    return {
        "arquivo": str(arquivo),
        "ok": not problemas_estrutura and all(resultado.ok for resultado in resultados),
        "problemas_estrutura": list(problemas_estrutura),
        "faixas": faixas,
    }


def gravar_relatorio(caminho: Path, relatorio: Mapping[str, object]) -> None:
    try:
        caminho.parent.mkdir(parents=True, exist_ok=True)
        caminho.write_text(
            f"{json.dumps(relatorio, ensure_ascii=False, indent=2)}\n",
            encoding="utf-8",
        )
    except OSError as error:
        raise ErroEntrada(f"gravar relatório JSON {caminho}: {error}") from error


def numero_nao_negativo(valor: str) -> float:
    numero = float(valor)
    if not math.isfinite(numero) or numero < 0:
        raise argparse.ArgumentTypeError("deve ser um número finito não negativo")
    return numero


def numero_dbfs(valor: str) -> float:
    numero = float(valor)
    if not math.isfinite(numero) or numero > 0:
        raise argparse.ArgumentTypeError("deve ser um número finito menor ou igual a zero")
    return numero


def criar_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Analisa a identidade de canais por tons FFT")
    parser.add_argument("arquivo_de_midia", type=Path)
    parser.add_argument("expected_json", type=Path)
    parser.add_argument("--json", type=Path, dest="saida_json")
    parser.add_argument("--tolerancia-db", type=numero_nao_negativo)
    parser.add_argument("--vazamento-db", type=numero_dbfs, default=-60.0)
    return parser


def executar_analise(argumentos: argparse.Namespace) -> int:
    expected = carregar_expected(argumentos.expected_json)
    faixas_midia = listar_faixas_audio(executar_ffprobe(argumentos.arquivo_de_midia))
    problemas_estrutura = validar_topologia(faixas_midia, expected)
    resultados: tuple[ResultadoCanal, ...] = ()

    if not problemas_estrutura:
        amostras = tuple(decodificar_faixa(argumentos.arquivo_de_midia, faixa) for faixa in faixas_midia)
        resultados = analisar_amostras(
            amostras,
            expected,
            argumentos.tolerancia_db,
            argumentos.vazamento_db,
        )
        print(formatar_tabela(resultados, argumentos.vazamento_db))
    else:
        print("Falhas de estrutura:")
        for problema in problemas_estrutura:
            print(f"- {problema}")

    relatorio = criar_relatorio_json(
        argumentos.arquivo_de_midia,
        faixas_midia,
        resultados,
        problemas_estrutura,
    )
    if argumentos.saida_json is not None:
        gravar_relatorio(argumentos.saida_json, relatorio)
    return 0 if relatorio["ok"] else 1


def main() -> int:
    argumentos = criar_parser().parse_args()
    try:
        return executar_analise(argumentos)
    except (ErroEntrada, ErroMidia, KeyError, ValueError) as error:
        print(f"erro: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
