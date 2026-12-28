"""Probe acceptance tests. Optional executables are only used in --fake mode."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import urlunsplit

import live_check
import pytest
from flows import Chat, answer, cancellation_ok
from live_check import HERE, REPO, main, parse_args
from processes import KEY
from reporting import REDACTED, CheckFailed, Redactor, Report
from settings import CAPTION_SETTINGS, MEETING_SETTINGS, copy_settings, select_profiles


def test_cli_defaults_and_fake_isolation():
    args = parse_args(["--rust", "backend.exe"])
    assert (args.part, args.device, args.user_root, args.fake) == ("all", "Vulkan1", None, False)
    assert args.out.parent == REPO / "work/rust/step5/live"
    assert args.out.name.startswith("run-")
    assert args.out != parse_args(["--rust", "backend.exe"]).out
    selected = parse_args(
        ["--rust", "backend.exe", "--part", "http", "--device", "CPU", "--out", "sample"]
    )
    assert (selected.part, selected.device, selected.out.name) == ("http", "CPU", "sample")
    with pytest.raises(SystemExit):
        parse_args([])
    with pytest.raises(SystemExit):
        parse_args(["--rust", "backend.exe", "--fake", "--user-root", "local"])


@pytest.mark.skipif(os.name != "nt", reason="Windows desktop backend")
def test_http_without_user_root_skips_without_starting_backend(tmp_path):
    out = tmp_path / "out"
    assert main(["--rust", "absent.exe", "--part", "http", "--out", str(out)]) == 0
    report = json.loads((out / "report.json").read_text("utf-8"))
    assert report["checks"]["http"]["status"] == "skipped"


def test_settings_copies_only_two_files_and_resolves_independent_choices(tmp_path):
    source = tmp_path / "user-root"
    (source / "data").mkdir(parents=True)
    isolated = tmp_path / "part"
    isolated.mkdir()
    settings = {
        "api_profiles": [
            {"id": "agent", "name": "codex", "connection": "codex"},
            {"id": "translation", "name": "Translate"},
            {"id": "summary", "name": "Summary", "api_key": KEY},
            {"id": "chat", "name": "Chat", "protocol": "responses"},
        ],
        "selected_api_profile": "summary",
        "chat_api_profile": "chat",
    }
    for name, value in (
        (MEETING_SETTINGS, settings),
        (CAPTION_SETTINGS, {"api_profile_id": "summary"}),
        ("model-settings.json", {}),
    ):
        (source / "data" / name).write_text(json.dumps(value), "utf-8")
    redactor = Redactor()
    selection = copy_settings(source, isolated, redactor)
    assert selection.require_http("summary").id == "summary"
    assert selection.require_http("chat").protocol == "responses"
    assert selection.require_http("translation").id == "summary"
    assert {item.name for item in (isolated / "data").iterdir()} == {
        MEETING_SETTINGS,
        CAPTION_SETTINGS,
    }
    for name in (MEETING_SETTINGS, CAPTION_SETTINGS):
        assert (source / "data" / name).read_bytes() == (isolated / "data" / name).read_bytes()
    assert KEY in redactor.literals
    assert select_profiles(settings, {}).require_http("translation").id == "translation"
    assert select_profiles({**settings, "chat_api_profile": ""}, {}).chat == "summary"
    assert select_profiles({"protocol": "anthropic"}, {}).require_http("summary").id == "default"
    with pytest.raises(CheckFailed, match="http_translation_profile_required"):
        select_profiles(settings, {"api_profile_id": "agent"}).require_http("translation")


@pytest.mark.parametrize(
    ("state", "observed", "limit", "allow_completed", "accepted", "expected"),
    [
        ("completed", 9.9, 1, True, False, True),
        ("completed", 10.005, 1, True, False, True),
        ("completed", 10.1, 1, True, True, False),
        ("completed", 10.1, 1, True, None, False),
        ("completed", 9.9, 2, False, False, False),
        ("cancelled", 10.999, 1, True, True, True),
        ("cancelled", 11, 1, True, True, False),
        ("cancelled", 9.9, 1, True, True, False),
        ("cancelled", 11.999, 2, False, True, True),
        ("cancelled", 12, 2, False, True, False),
        ("failed", 10.1, 1, True, False, False),
        ("interrupted", 10.1, 1, True, False, False),
    ],
)
def test_cancellation_deadlines(state, observed, limit, allow_completed, accepted, expected):
    assert (
        cancellation_ok(
            state, observed, 10, limit, allow_completed=allow_completed, cancel_accepted=accepted
        )
        == expected
    )


def test_chat_updated_requires_matching_meeting_assistant_and_request():
    chat = Chat(0, 0.0, "meeting", "request")
    records = [
        {"request_id": "other", "role": "assistant", "status": "completed"},
        {"request_id": "request", "role": "user", "status": "completed"},
        {"request_id": "request", "role": "assistant", "status": "pending"},
    ]
    event = {"name": "chat.updated", "payload": {"meeting_id": "meeting", "messages": records}}
    assert chat.message(event) is None
    terminal = {"request_id": "request", "role": "assistant", "status": "cancelled"}
    records.append(terminal)
    assert chat.message(event) is terminal
    event["payload"]["meeting_id"] = "other"
    assert chat.message(event) is None


def test_report_redacts_nested_keys_and_literal_credentials_before_truncation(tmp_path):
    report = Report(fake=True)
    report.redactor.collect(
        {
            "api_key": KEY,
            "api_profiles": [
                {
                    "api_key": " second-credential ",
                    "base_url": urlunsplit(
                        ("https", "alice:pass%21@example.test", "/v1", "key=url-credential", "")
                    ),
                    "model": "private-model-name",
                }
            ],
        }
    )
    report.record(
        "summary",
        "fail",
        elapsed=0.125,
        code="request_failed",
        text=("字" * 77) + KEY + " pass! second-credential",
        wire={"configuration": [{"Authorization": {"header": "private"}, "other": "alice"}]},
        translation="second-credential and url-credential from private-model-name",
    )

    assert report.write(tmp_path) == 1
    for path in tmp_path.rglob("*"):
        for secret in (
            KEY,
            KEY[:3],
            "private",
            "alice",
            "pass!",
            "pass%21",
            "second-credential",
            "url-credential",
        ):
            assert secret not in path.read_text("utf-8")
    result = json.loads((tmp_path / "report.json").read_text("utf-8"))
    summary = result["checks"]["summary"]
    assert not result["passed"]
    assert len(summary["answer_excerpt"]) == 80
    assert summary["elapsed_ms"] == 125
    assert summary["wire"]["configuration"] == [{"Authorization": REDACTED, "other": REDACTED}]


@pytest.mark.skipif(os.name != "nt", reason="Windows desktop backend")
def test_fake_end_to_end(tmp_path):
    executable = os.environ.get("LC_STEP5_TEST_BACKEND")
    if not executable or not os.environ.get("LC_FAKE_AGENT_EXE") or not shutil.which("cl.exe"):
        pytest.skip("requires LC_STEP5_TEST_BACKEND, LC_FAKE_AGENT_EXE and x64 cl.exe")
    out = tmp_path / "out"
    result = subprocess.run(
        [
            sys.executable,
            str(HERE / "live_check.py"),
            "--rust",
            executable,
            "--part",
            "all",
            "--fake",
            "--out",
            str(out),
        ],
        cwd=REPO,
        capture_output=True,
        timeout=90,
        check=False,
    )
    assert {path.name for path in out.iterdir()} == {"report.json", "report.md"}
    for path in out.rglob("*"):
        assert not path.is_file() or KEY.encode("utf-8") not in path.read_bytes()
    report = json.loads((out / "report.json").read_text("utf-8"))
    assert result.returncode == 0, report
    assert report["passed"]
    rows = report["checks"]
    for kind in ("version", "catalog", "chat"):
        for agent in ("codex", "agy"):
            assert rows[f"agent.{agent}.{kind}"]["status"] == "pass"
    assert rows["agent.codex.summary"]["answer_length"] > 0
    assert rows["agent.agy.cancel"]["observed_processes"] >= 2
    assert rows["agent.agy.cancel"]["remaining_processes"] == 0
    assert not rows["agent.agy.cancel"]["werfault_observed"]
    assert rows["http.models"]["model_count"] == 1
    assert rows["http.summary"]["answer_length"] > 0
    assert rows["http.chat"]["answer_length"] > 0
    counts = rows["http.translation"]["counts"]
    assert counts["ready"] >= 1 and counts["error"] == counts["skipped"] == 0
    assert rows["http.translation"]["translations"][0] == "Synthetic transcript."
    for delay in (50, 150, 400, 1000):
        row = rows[f"http.cancel_{delay}ms"]
        assert row["terminal_state"] == "cancelled"
        assert row["cancel_to_terminal_ms"] < 1000
    for moment in ("before", "after"):
        assert rows[f"http.resources_{moment}"]["handles"] > 0
        assert rows[f"http.resources_{moment}"]["threads"] > 0


def test_http_profile_override_only_changes_isolated_copy(tmp_path):
    source = tmp_path / "user"
    (source / "data").mkdir(parents=True)
    settings = {
        "selected_api_profile": "agent",
        "chat_api_profile": "agent",
        "chat_model": "agent-model",
        "api_profiles": [
            {"id": "agent", "name": "codex", "connection": "codex"},
            {"id": "a", "name": "first", "connection": "http", "api_key": "sk-first-secret"},
            {"id": "b", "name": "second", "connection": "http", "api_key": "sk-second-secret"},
        ],
    }
    original = json.dumps(settings).encode("utf-8")
    (source / "data" / MEETING_SETTINGS).write_bytes(original)
    root = tmp_path / "run"
    root.mkdir()
    selection = copy_settings(source, root, Redactor(), "second")
    assert (selection.summary, selection.chat, selection.translation) == ("b", "b", "b")
    assert selection.require_http("summary").id == "b"
    copied = json.loads((root / "data" / MEETING_SETTINGS).read_text("utf-8"))
    assert copied["selected_api_profile"] == copied["chat_api_profile"] == "b"
    assert copied["chat_model"] == ""
    assert set(copied) == set(settings)
    assert (source / "data" / MEETING_SETTINGS).read_bytes() == original
    (tmp_path / "run2").mkdir()
    with pytest.raises(CheckFailed) as failure:
        copy_settings(source, tmp_path / "run2", Redactor(), "codex")
    assert failure.value.code == "http_profile_not_found"


@pytest.mark.parametrize(("previous", "expected"), [("old", ""), ("new", "override")])
def test_http_profile_override_without_chat_profile(tmp_path, previous, expected):
    source = tmp_path / "source"
    isolated = tmp_path / "isolated"
    (source / "data").mkdir(parents=True)
    isolated.mkdir()
    settings = {
        "selected_api_profile": previous,
        "chat_model": "override",
        "api_profiles": [{"id": "new", "name": "New"}],
    }
    (source / "data" / MEETING_SETTINGS).write_text(json.dumps(settings), "utf-8")

    selection = copy_settings(source, isolated, Redactor(), "new")

    copied = json.loads((isolated / "data" / MEETING_SETTINGS).read_text("utf-8"))
    assert "chat_api_profile" not in copied
    assert copied["chat_model"] == expected
    assert selection.chat == "new"


def test_chat_error_is_redacted_before_truncation(monkeypatch, tmp_path):
    message = {"status": "failed", "text": "", "error": "字" * 195 + KEY}
    chat = SimpleNamespace(sent=0, terminal=lambda *_: (0, message))
    monkeypatch.setattr(Chat, "send", lambda _: chat)
    report = Report(fake=True)
    report.redactor.collect({"api_key": KEY})

    assert not report.run("http.chat", lambda: answer(None, report.redactor.text))
    assert report.write(tmp_path) == 1

    for path in tmp_path.iterdir():
        result = path.read_text("utf-8")
        assert KEY[:5] not in result
        assert "字" * 195 + REDACTED[:5] in result


def test_url_redaction_preserves_short_public_parameters(tmp_path):
    report = Report(fake=True)
    url = (
        "alice:pass%21@Example.TEST/v1/?v=1&api%5Fkey=ab7&sample=long-opaque-value"
        "#page=two&sig=cd8&cursor=long-fragment-value"
    )
    report.redactor.collect({"base_url": url})
    for literal in (
        "alice",
        "pass!",
        "pass%21",
        "EXAMPLE.test",
        "ab7",
        "long-opaque-value",
        "cd8",
        "long-fragment-value",
        "https://" + url.replace("/v1/?", "/v1?"),
    ):
        assert report.redactor.text(literal) == REDACTED
    for origin, host in (
        ("127.0.0.5:8080/v1/", "127.0.0.5"),
        ("[::1]:8080/v1/", "::1"),
        ("localhost:8080/v1/", "localhost"),
    ):
        report.redactor.collect({"base_url": origin})
        assert report.redactor.text(host) == host
    report.record("http.models", "pass", model_count=1, text="v=1 and page=two")

    assert report.write(tmp_path) == 0
    for path in tmp_path.iterdir():
        assert "v=1 and page=two" in path.read_text("utf-8")
    assert "model_count：1" in (tmp_path / "report.md").read_text("utf-8")


@pytest.mark.parametrize("unlink_fails", [False, True])
def test_http_settings_cleanup_after_check_error(tmp_path, monkeypatch, unlink_fails):
    source = tmp_path / "source"
    (source / "data").mkdir(parents=True)
    (source / "data" / MEETING_SETTINGS).write_text(json.dumps({"api_key": KEY}), "utf-8")
    (source / "data" / CAPTION_SETTINGS).write_text("{}", "utf-8")
    out = tmp_path / "report"
    out.mkdir()
    args = SimpleNamespace(fake=False, user_root=source, http_profile=None)
    isolated = []
    attempted = []
    real_unlink = Path.unlink

    def fail_check(_args, root):
        isolated.append(root)
        assert not root.is_relative_to(out)
        for name in (MEETING_SETTINGS, CAPTION_SETTINGS):
            assert (root / "data" / name).is_file()
        raise OSError(str(root))

    def record_unlink(path, **kwargs):
        if isolated and path.parent == isolated[0] / "data":
            attempted.append(path.name)
            if unlink_fails and path.name == MEETING_SETTINGS:
                raise PermissionError(str(path))
        return real_unlink(path, **kwargs)

    monkeypatch.setattr(live_check, "prepare_backend", fail_check)
    monkeypatch.setattr(Path, "unlink", record_unlink)
    report = Report(fake=False)

    live_check.run_part("http", args, report)

    assert attempted == [MEETING_SETTINGS, CAPTION_SETTINGS]
    assert not isolated[0].exists()
    assert report.checks["http.run"]["error_code"] == "OSError"
    warning = report.checks.get("http.settings_cleanup")
    if unlink_fails:
        assert warning["status"] == "warning"
        assert warning["error_code"] == "isolated_settings_cleanup_failed"
    else:
        assert warning is None
    assert report.write(out) == 1
    for path in out.iterdir():
        text = path.read_text("utf-8")
        assert KEY not in text
        assert str(isolated[0]) not in text
