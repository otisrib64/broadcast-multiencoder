"""Keep openapi.yaml true. `answers/` holds real answers of bme-control, recorded by `record_answers.py`."""
import copy
import json
import re
from pathlib import Path

import pytest
import yaml
from jsonschema import Draft202012Validator

SPEC = yaml.safe_load((Path(__file__).parents[2] / "crates/control/openapi.yaml").read_text())
ANSWERS = sorted((Path(__file__).parent / "answers").glob("*.json"))
METHODS = ("get", "post", "put", "patch", "delete")


def resolve(node: dict) -> dict:
    while "$ref" in node:
        target = SPEC
        for key in node["$ref"].removeprefix("#/").split("/"):
            target = target[key]
        node = target
    return node


def closed(spec: dict) -> dict:
    """The same description, but a field that it does not name is an error."""
    spec = copy.deepcopy(spec)

    def close(node: object, is_part: bool = False) -> None:
        if isinstance(node, list):
            for item in node:
                close(item, is_part)
        elif isinstance(node, dict):
            is_object = isinstance(node.get("properties"), dict)
            if (is_object or "allOf" in node) and not is_part and "additionalProperties" not in node:
                node["unevaluatedProperties"] = False
            for key, value in node.items():
                close(value, key == "allOf")

    # Alarm is also a part of ProgramAlarm, which adds a field to it.
    for name, schema in spec["components"]["schemas"].items():
        close(schema, name == "Alarm")
    return spec


def mistakes(value: object, schema: dict, spec: dict) -> list[str]:
    validator = Draft202012Validator({**schema, "components": spec["components"]})
    return [f"{error.json_path}: {error.message[:200]}" for error in validator.iter_errors(value)]


def described_operation(method: str, path: str) -> dict:
    for template, item in SPEC["paths"].items():
        if re.fullmatch(re.sub(r"\{\w+\}", "[^/]+", template), path.split("?")[0]):
            return item[method.lower()]
    raise AssertionError(f"{path} is not described")


def answer_schema(operation: dict, status: int) -> dict:
    answers = operation["responses"]
    assert str(status) in answers, f"status {status} is not described"
    return resolve(answers[str(status)])["content"]["application/json"]["schema"]


def examples() -> list:
    found = []
    for path, item in SPEC["paths"].items():
        for method in METHODS:
            if method not in item:
                continue
            bodies = {"request": item[method].get("requestBody", {}), **item[method]["responses"]}
            for part, body in bodies.items():
                content = resolve(body).get("content", {}).get("application/json", {})
                values = [resolve(example)["value"] for example in content.get("examples", {}).values()]
                values += [content["example"]] if "example" in content else []
                found += [pytest.param(value, content["schema"], id=f"{method} {path} {part} {number}")
                          for number, value in enumerate(values)]
    return found


@pytest.mark.parametrize("file", ANSWERS, ids=lambda file: file.stem)
def test_describes_every_field_of_a_real_answer(file: Path) -> None:
    answer = json.loads(file.read_text())
    schema = answer_schema(described_operation(answer["method"], answer["path"]), answer["status"])
    assert mistakes(answer["body"], schema, closed(SPEC)) == []


@pytest.mark.parametrize("value, schema", examples())
def test_gives_examples_that_match_their_schema(value: object, schema: dict) -> None:
    assert mistakes(value, schema, SPEC) == []


def test_rejects_an_answer_that_changed() -> None:
    answer = json.loads((Path(__file__).parent / "answers/programs-live.json").read_text())
    schema = answer_schema(described_operation(answer["method"], answer["path"]), 200)

    def after(change) -> list[str]:
        body = copy.deepcopy(answer["body"])
        change(body[0])
        return mistakes(body, schema, closed(SPEC))

    assert after(lambda program: program.pop("name"))
    assert after(lambda program: program.update(channel_count="8"))
    assert after(lambda program: program["engine"]["status"].update(new_field=1))
    assert after(lambda program: program["engine"]["status"]["ingest_health"].update(status="fine"))


def test_names_every_operation_once() -> None:
    names = [item[method].get("operationId") for item in SPEC["paths"].values() for method in METHODS if method in item]
    assert None not in names and len(set(names)) == len(names)
