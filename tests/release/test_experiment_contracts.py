"""Check experiment contracts without audio, real reports, models or package installation."""

import runpy
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
NATIVE = ROOT / "experiments/native-qwen"


@pytest.mark.parametrize("folder", ["native-qwen", "endpoint-resources"])
def test_local_dependencies_match_project_metadata(folder):
    experiment = ROOT / "experiments" / folder
    # Only inspect the two local project declarations, not remote artifacts.
    sections = (experiment / "uv.lock").read_text("utf-8").split("[[package]]")[1:]
    local = {}
    for section in sections:
        if "source = { editable" in section or "source = { virtual" in section:
            package = tomllib.loads("[[package]]" + section)["package"][0]
            local[package["name"]] = package
    for directory in (ROOT, experiment):
        project = tomllib.loads((directory / "pyproject.toml").read_text("utf-8"))["project"]
        package = local[project["name"]]
        requirements = package["metadata"]["requires-dist"]
        assert {
            item["name"] + item.get("specifier", "")
            for item in requirements
            if not item.get("marker")
        } == set(project["dependencies"])
        assert {item["name"] for item in package["dependencies"]} == {
            item["name"] for item in requirements if not item.get("marker")
        }
        for extra, dependencies in project.get("optional-dependencies", {}).items():
            assert {
                item["name"] + item.get("specifier", "")
                for item in requirements
                if item.get("marker") == f"extra == '{extra}'"
            } == set(dependencies)


def test_current_manifest_and_malformed_entries(tmp_path):
    validate = runpy.run_path(str(NATIVE / "summarize_acceptance.py"))["validate_manifest"]
    (tmp_path / "native").mkdir()
    (tmp_path / "native/LICENSE").write_bytes(b"test")
    entry = {"path": "native/LICENSE", "bytes": 4}
    validate(tmp_path, {"files": [entry]})
    for files in (
        [],
        [entry, entry],
        [dict(entry, bytes=3)],
        [dict(entry, path="../outside")],
        [dict(entry, path="native")],
        [dict(entry, path="missing")],
    ):
        with pytest.raises(ValueError):
            validate(tmp_path, {"files": files})


def test_paired_samples_require_the_same_corpus_and_sample():
    pairs = runpy.run_path(str(NATIVE / "summarize_acceptance.py"))["paired_samples"]
    sample = {"id": 1, "language": "en", "reference": "hello", "seconds": 1}
    data = {"corpus_revision": "test", "samples": [sample]}
    assert list(pairs(data, data)) == [(sample, sample)]
    for other in [dict(data, corpus_revision="other"), dict(data, samples=[dict(sample, id=2)])]:
        with pytest.raises(ValueError):
            list(pairs(data, other))


@pytest.mark.parametrize("minutes", [-1, 0, 1])
def test_soak_minutes_before_output_or_runtime_imports(tmp_path, minutes):
    parse = runpy.run_path(str(NATIVE / "soak_native.py"))["parse_args"]
    output = tmp_path / "new"
    args = ["--size", "0.6", "--output", str(output), "--minutes", str(minutes)]
    if minutes > 0:
        assert parse(args).minutes == minutes
    else:
        with pytest.raises(SystemExit) as error:
            parse(args)
        assert error.value.code == 2
    assert not output.exists()


def test_archived_probes_are_not_instructions():
    doc = (ROOT / "docs/qwen-streaming-memory-audit.md").read_text("utf-8")
    assert "已归档" in doc
    for script in ["audit_qwen_streaming.py", "probe_qwen_memory.py"]:
        assert script in doc and f"scripts/{script}" not in doc
        assert not (ROOT / "scripts" / script).exists()
