"""Regression checks for the strict comparison and credential boundaries."""

from pathlib import Path

import pytest
from normalize_wire import Aliases, compare_runs
from processes import KEY, Backend, CheckError, Wire, step2_compare


def test_response_id_and_event_sequence_stay_literal():
    quote = step2_compare.decode_json
    base = [
        quote('{"type":"response","id":1.0,"result":{"sequence":0}}'),
        quote('{"type":"event","seq":1,"name":"transcript","payload":{"end_seconds":1.0}}'),
    ]
    root = Path.cwd()
    expected = {"frames": Aliases(root).frames(base)}
    for index, key, replacement in (
        (0, "id", 1),
        (1, "seq", 2),
        (1, "payload", {"end_seconds": 1}),
    ):
        modified = [dict(frame) for frame in base]
        modified[index][key] = replacement
        actual = {"frames": Aliases(root).frames(modified)}
        assert key in compare_runs(expected, actual)


def test_note_ids_share_aliases_with_rows_and_references():
    root = Path.cwd()
    group_id = "00000000000040008000000000000001"
    note_id = "00000000000040008000000000000002"
    stamp = "2026-01-01T00:00:00+00:00"
    group = {"id": group_id, "title": "分组", "created_at": stamp, "updated_at": stamp}
    note = {**group, "id": note_id, "group_id": group_id}
    alias = Aliases(root)
    left, right = alias.value([group, note])
    assert left["id"] == right["group_id"]
    assert left["id"] != right["id"]
    assert alias.value(group_id) == group_id


def test_http_bodies_compare_bytes_even_when_json_is_equivalent():
    expected = {"http": [("/v1/responses", b'{"model": "fixture"}')]}
    actual = {"http": [("/v1/responses", b'{"model":"fixture"}')]}
    assert "字节 9" in compare_runs(expected, actual)


def test_only_settings_editor_may_receive_credentials():
    wire = Wire(Backend("test", (), 1), Path.cwd(), None, None)
    wire._check_secrets(
        {
            "type": "event",
            "name": "configuration",
            "payload": {"api_key": KEY, "api_profiles": [{"api_key": KEY}]},
        }
    )
    for frame in (
        {"type": "event", "name": "chat.updated", "payload": {"context": {"error": KEY}}},
        {"type": "event", "name": "configuration", "payload": {"api_profiles": [{"model": KEY}]}},
        {"type": "response", "id": "chat.context.reset", "result": {"error": KEY}},
    ):
        with pytest.raises(CheckError, match="协议暴露了测试密钥") as failure:
            wire._check_secrets(frame)
        assert KEY not in str(failure.value)


def test_chat_row_timestamp_can_coincide_with_an_unrelated_row():
    root = Path.cwd()
    first = "2026-01-01T00:00:00.000001+00:00"
    second = "2026-01-01T00:00:00.000002+00:00"
    user = {"role": "user", "created_at": first, "request_id": "fixture", "through_entry": 1}
    assistant = {**user, "role": "assistant"}
    records = [user, assistant, assistant]
    separate = [user, {**assistant, "created_at": second}, {**assistant, "created_at": second}]
    changed = [user, assistant, {**assistant, "created_at": second}]
    assert Aliases(root).value(records) == Aliases(root).value(separate)
    assert Aliases(root).value(records) != Aliases(root).value(changed)
