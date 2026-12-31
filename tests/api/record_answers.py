"""Record real answers of bme-control again, after a change of the API.

    PATH=target/debug:$PATH BME_E2E_HEIGHT=720 python3 tests/api/record_answers.py

It needs what the end-to-end tests need (docs/development.md) and takes about 30 s.
"""
import json
import shutil
import signal
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests" / "e2e"))
from checks import on_air  # noqa: E402
from rig import TOKEN, Rig  # noqa: E402

ANSWERS = Path(__file__).parent / "answers"
PORT = 27090
PROGRAM = "/api/v1/programs/pgm1"


def record(name: str, method: str, path: str, body: dict | None = None, token: str = TOKEN) -> None:
    request = urllib.request.Request(
        f"http://127.0.0.1:{PORT}{path}", method=method, data=json.dumps(body).encode() if body else None,
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json",
                 "X-BME-Operator": "ana"})
    try:
        with urllib.request.urlopen(request, timeout=8) as response:
            status, text = response.status, response.read()
    except urllib.error.HTTPError as error:
        status, text = error.code, error.read()
    answer = {"method": method, "path": path, "status": status, "body": json.loads(text)}
    (ANSWERS / f"{name}.json").write_text(json.dumps(answer, indent=1) + "\n")


def main() -> None:
    control = shutil.which("bme-control")
    if control is None:
        raise SystemExit("bme-control is not on the path")
    with Rig("record_answers", 27000, "x264", keeps_state=True) as rig:
        on_air(rig)
        rig._spawn("control", [control, "--bind", f"127.0.0.1:{PORT}", "--config", str(rig.config),
                               "--engine", f"pgm1=http://127.0.0.1:{rig.api_port}"], {"BME_API_TOKEN": TOKEN})
        rig.start_sender(60)
        rig.wait_live()
        time.sleep(6)  # The alarms of the start end after 3 s.
        record("programs-live", "GET", "/api/v1/programs")
        record("info", "GET", "/api/v1/info")
        record("program-config", "GET", f"{PROGRAM}/config")
        record("program-info", "GET", f"{PROGRAM}/info")
        record("audio-mapping", "GET", f"{PROGRAM}/audio/mapping")
        mapping = json.loads((ANSWERS / "audio-mapping.json").read_text())["body"]
        edit = {"destinations": mapping["destinations"][:1], "if_revision": "read-too-long-ago"}
        record("error-409-mapping", "PUT", f"{PROGRAM}/audio/mapping", edit)
        record("error-401", "GET", "/api/v1/programs", token="x" * 20)
        record("error-404-destination", "POST", f"{PROGRAM}/destinations/nope/stop")
        record("error-422-field", "PATCH", f"{PROGRAM}/delays", {"video": 3})
        record("destination-stop", "POST", f"{PROGRAM}/destinations/rtmp/stop")
        record("destination-start", "POST", f"{PROGRAM}/destinations/rtmp/start")
        rig.wait_streaming("rtmp")
        rig.signal("sender", signal.SIGKILL)
        rig.signal("rtmp_server", signal.SIGKILL)
        time.sleep(8)  # A destination raises its alarm after 3 s.
        record("programs-input-and-destination-lost", "GET", "/api/v1/programs")
        record("alarms-input-and-destination-lost", "GET", "/api/v1/alarms")
        rig.signal("engine", signal.SIGKILL)
        time.sleep(3)
        record("programs-engine-dead", "GET", "/api/v1/programs")
        record("alarms-engine-dead", "GET", "/api/v1/alarms")
        record("events-history-end", "GET", "/api/v1/events/history?limit=60")


if __name__ == "__main__":
    main()
