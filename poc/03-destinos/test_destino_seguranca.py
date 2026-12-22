from __future__ import annotations

import pytest

from destino_seguranca import (
    montar_descricao_pipeline,
    redigir_segredos,
    validar_endereco_rtmp,
    validar_uri_srt,
)


@pytest.mark.parametrize(
    "uri",
    [
        "srt://127.0.0.1:9000",
        "srt://127.0.0.1:9000?mode=caller&latency=200",
        "srt://ingest.example.com:8890?mode=caller&streamid=publish:pgm1&passphrase=segredo123456&pbkeylen=16",
    ],
)
def test_aceita_uri_srt_valida(uri: str) -> None:
    assert validar_uri_srt(uri) == uri


@pytest.mark.parametrize(
    ("uri", "fragmento_esperado", "segredo_proibido"),
    [
        ("http://127.0.0.1:9000", "srt://", None),
        ("srt://127.0.0.1:9000?latency", "latency", None),
        ("srt://127.0.0.1:9000?minha_senha_super_secreta", "chave desconhecida", "minha_senha_super_secreta"),
        ("srt://127.0.0.1:9000?mode=caller&streamid=pub#fragment", "fragmento '#'", None),
        ('srt://127.0.0.1:9000?mode=caller" ! fakesink', "caracteres inválidos", None),
    ],
)
def test_rejeita_uri_srt_invalida_sem_vazar_segredo(
    uri: str,
    fragmento_esperado: str,
    segredo_proibido: str | None,
) -> None:
    with pytest.raises(ValueError) as erro:
        validar_uri_srt(uri)
    mensagem = str(erro.value)
    assert fragmento_esperado in mensagem
    if segredo_proibido is not None:
        assert segredo_proibido not in mensagem


@pytest.mark.parametrize(
    ("entrada", "esperado", "segredo"),
    [
        (
            "falha em rtmp://a.rtmp.youtube.com/live2/xxxx-yyyy-zzzz",
            "falha em rtmp://a.rtmp.youtube.com/live2/[REDACTED]",
            "xxxx-yyyy-zzzz",
        ),
        (
            "falha em rtmps://live-api-s.facebook.com:443/rtmp/FB-12345-secret?ds=1",
            "falha em rtmps://live-api-s.facebook.com:443/rtmp/[REDACTED]",
            "FB-12345-secret",
        ),
        (
            "erro srt://host:9000?mode=caller&passphrase=SuperSecret99&streamid=pub:chan1",
            "erro srt://host:9000?mode=caller&passphrase=[REDACTED]&streamid=[REDACTED]",
            "SuperSecret99",
        ),
        (
            "auth rtmp://operador:senha123@ingest.local/live/chave99",
            "auth rtmp://[REDACTED]@ingest.local/live/[REDACTED]",
            "senha123",
        ),
    ],
)
def test_redige_segredos_em_mensagens_e_logs(entrada: str, esperado: str, segredo: str) -> None:
    resultado = redigir_segredos(entrada)
    assert resultado == esperado
    assert segredo not in resultado


def test_monta_pipeline_srt_com_wait_for_connection_e_fila_leaky() -> None:
    desc = montar_descricao_pipeline("srt", "srt://127.0.0.1:8890?mode=caller&latency=200")
    assert "wait-for-connection=true" in desc
    assert "queue name=fila_srt" in desc
    assert "leaky=downstream" in desc
    assert "max-size-buffers=0 max-size-bytes=0" in desc


def test_monta_pipeline_rtmp_com_location_entre_aspas() -> None:
    desc = montar_descricao_pipeline("rtmp", "rtmp://127.0.0.1:1935/live/dest_a")
    assert 'rtmp2sink name=sink sync=false location="rtmp://127.0.0.1:1935/live/dest_a"' in desc


def test_rejeita_rtmp_com_injecao_de_pipeline() -> None:
    with pytest.raises(ValueError):
        validar_endereco_rtmp("rtmp://127.0.0.1/live/k ! fakesink")
