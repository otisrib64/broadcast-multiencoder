from __future__ import annotations

import pytest

from destination_safety import (
    build_pipeline_description,
    redact_secrets,
    validate_rtmp_address,
    validate_srt_uri,
)


@pytest.mark.parametrize(
    "uri",
    [
        "srt://127.0.0.1:9000",
        "srt://127.0.0.1:9000?mode=caller&latency=200",
        "srt://ingest.example.com:8890?mode=caller&streamid=publish:pgm1&passphrase=secret123456&pbkeylen=16",
    ],
)
def test_accepts_valid_srt_uri(uri: str) -> None:
    assert validate_srt_uri(uri) == uri


@pytest.mark.parametrize(
    ("uri", "expected_fragment", "forbidden_secret"),
    [
        ("http://127.0.0.1:9000", "srt://", None),
        ("srt://127.0.0.1:9000?latency", "latency", None),
        ("srt://127.0.0.1:9000?my_super_secret_password", "unknown key", "my_super_secret_password"),
        ("srt://127.0.0.1:9000?mode=caller&streamid=pub#fragment", "fragment '#'", None),
        ('srt://127.0.0.1:9000?mode=caller" ! fakesink', "invalid characters", None),
    ],
)
def test_rejects_invalid_srt_uri_without_leaking_secret(
    uri: str,
    expected_fragment: str,
    forbidden_secret: str | None,
) -> None:
    with pytest.raises(ValueError) as err:
        validate_srt_uri(uri)
    message = str(err.value)
    assert expected_fragment in message
    if forbidden_secret is not None:
        assert forbidden_secret not in message


@pytest.mark.parametrize(
    ("text", "expected", "secret"),
    [
        (
            "failed at rtmp://a.rtmp.youtube.com/live2/xxxx-yyyy-zzzz",
            "failed at rtmp://a.rtmp.youtube.com/live2/[REDACTED]",
            "xxxx-yyyy-zzzz",
        ),
        (
            "failed at rtmps://live-api-s.facebook.com:443/rtmp/FB-12345-secret?ds=1",
            "failed at rtmps://live-api-s.facebook.com:443/rtmp/[REDACTED]",
            "FB-12345-secret",
        ),
        (
            "error srt://host:9000?mode=caller&passphrase=SuperSecret99&streamid=pub:chan1",
            "error srt://host:9000?mode=caller&passphrase=[REDACTED]&streamid=[REDACTED]",
            "SuperSecret99",
        ),
        (
            "auth rtmp://operator:password123@ingest.local/live/key99",
            "auth rtmp://[REDACTED]@ingest.local/live/[REDACTED]",
            "password123",
        ),
    ],
)
def test_redacts_secrets_in_messages_and_logs(text: str, expected: str, secret: str) -> None:
    result = redact_secrets(text)
    assert result == expected
    assert secret not in result


def test_builds_srt_pipeline_with_wait_for_connection_and_leaky_queue() -> None:
    desc = build_pipeline_description("srt", "srt://127.0.0.1:8890?mode=caller&latency=200")
    assert "wait-for-connection=true" in desc
    assert "queue name=srt_queue" in desc
    assert "leaky=downstream" in desc
    assert "max-size-buffers=0 max-size-bytes=0" in desc


def test_builds_rtmp_pipeline_with_quoted_location() -> None:
    desc = build_pipeline_description("rtmp", "rtmp://127.0.0.1:1935/live/dest_a")
    assert 'rtmp2sink name=sink sync=false location="rtmp://127.0.0.1:1935/live/dest_a"' in desc


def test_rejects_rtmp_with_pipeline_injection() -> None:
    with pytest.raises(ValueError):
        validate_rtmp_address("rtmp://127.0.0.1/live/k ! fakesink")
