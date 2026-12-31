#!/usr/bin/env python3
"""Follow every program of one bme-control in a terminal. Example, not a product.

It prints the state, then each event as it happens. After a lost connection it
asks for the events in between. Python 3.11 or later, standard library only.

    BME_CONTROL_URL=http://127.0.0.1:8080 BME_API_TOKEN=... python3 watch.py
"""
import json
import os
import time
import urllib.error
import urllib.request

BASE_URL = os.environ.get("BME_CONTROL_URL", "http://127.0.0.1:8080").rstrip("/") + "/api/v1"
TOKEN = os.environ.get("BME_API_TOKEN", "")
STATE_TIMEOUT_S = 5
# The service sends a comment every 15 s when nothing happens. A longer silence is a lost connection.
STREAM_TIMEOUT_S = 25
LONGEST_WAIT_S = 15


def open_url(path, timeout_s, extra_headers=None):
    headers = dict(extra_headers or {})
    if TOKEN:
        headers["Authorization"] = f"Bearer {TOKEN}"
    request = urllib.request.Request(BASE_URL + path, headers=headers)
    return urllib.request.urlopen(request, timeout=timeout_s)


def describe_destination(destination):
    state = destination["state"]
    text = f"{destination['id']}={state['state']}"
    if state["state"] == "reconnecting":
        text += f" (attempt {state['attempt']})"
    return text


def describe_program(program):
    engine = program["engine"]
    if engine["link"] != "online":
        # There is no status without an engine. Never print the last known one as if it were current.
        return f"{program['id']}: UNKNOWN, engine {engine['link']} {engine.get('error', '')}"
    status = engine["status"]
    liveness = status["liveness"]
    if liveness["contingency_slate_active"]:
        picture = "SLATE"
    elif liveness["contingency_freeze_active"]:
        picture = "FROZEN"
    else:
        picture = "live"
    destinations = ", ".join(describe_destination(item) for item in status["destinations"])
    return f"{program['id']}: input {status['ingest_health']['status']}, picture {picture}, {destinations}"


def describe_alarm(alarm):
    place = alarm["program"]
    if "destination" in alarm:
        place += f"/{alarm['destination']}"
    return f"  {alarm['severity'].upper()} {place} {alarm['code']}: {alarm['reason']}"


def print_state():
    with open_url("/programs", STATE_TIMEOUT_S) as answer:
        programs = json.load(answer)
    with open_url("/alarms", STATE_TIMEOUT_S) as answer:
        alarms = json.load(answer)
    print(time.strftime("--- %H:%M:%S"))
    for program in programs:
        print(describe_program(program))
    for alarm in alarms:
        print(describe_alarm(alarm))


def read_messages(stream):
    """Yield (id, type, data) for each server-sent message, and None for a sign of life."""
    message = {}
    for raw_line in stream:
        line = raw_line.decode().rstrip("\r\n")
        if line.startswith(":"):
            yield None
        elif line:
            name, _, value = line.partition(":")
            message[name] = value.removeprefix(" ")
        elif "data" in message:
            yield message.get("id"), message.get("event", "message"), json.loads(message["data"])
            message = {}


def follow_events(last_id):
    """Print events until the connection ends. Yields the id to continue from."""
    headers = {"Last-Event-ID": last_id} if last_id else {}
    with open_url("/events/stream", STREAM_TIMEOUT_S, headers) as stream:
        for message in read_messages(stream):
            if message is None:
                print_state()
                continue
            event_id, kind, data = message
            if kind == "missed":
                print(f"{data['events']} events are gone. Reading the state again.")
                print_state()
                continue
            clock = time.strftime("%H:%M:%S", time.localtime(data["at_ms"] / 1000))
            print(f"{clock} {data['level']} {data.get('program', '-')} {data['type']} {json.dumps(data['details'])}")
            yield event_id


def main():
    last_id = None
    wait_s = 1
    while True:
        try:
            print_state()
            for last_id in follow_events(last_id):
                wait_s = 1
            problem = "the event stream ended"
        except urllib.error.HTTPError as error:
            problem = f"HTTP {error.code}"
            if error.code == 401:
                raise SystemExit("bme-control refused the token. Check BME_API_TOKEN.") from error
        except (OSError, ValueError) as error:
            problem = str(error)
        print(f"NO DATA from bme-control ({problem}). The state above is OLD. Next try in {wait_s} s.")
        time.sleep(wait_s)
        wait_s = min(wait_s * 2, LONGEST_WAIT_S)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
