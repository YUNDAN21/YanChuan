import json
import sqlite3

import pytest
from livecaptions_backend.protocol import Router
from livecaptions_meetings import MeetingStore
from livecaptions_service import DesktopService


def test_newer_meeting_is_read_only_and_never_discloses_source(tmp_path):
    events = []
    service = DesktopService(tmp_path, observer=events.append)
    store = MeetingStore.create(tmp_path / "data/meetings", "会议")
    store.append("a", 0, 1, "发言")
    directory = store.directory
    store.close()
    with sqlite3.connect(directory / "meeting.sqlite3") as db:
        db.executescript("""
            ALTER TABLE meeting ADD COLUMN file_processed_ms INTEGER DEFAULT 1000;
            ALTER TABLE meeting ADD COLUMN file_total_ms INTEGER DEFAULT 3000;
            ALTER TABLE meeting ADD COLUMN file_position INTEGER DEFAULT 987;
            ALTER TABLE meeting ADD COLUMN file_source TEXT DEFAULT 'hidden-source';
            ALTER TABLE meeting ADD COLUMN file_chunks INTEGER DEFAULT 1;
            CREATE TABLE speaker_settings(id INTEGER);
        """)
    text = directory / "transcript.md"
    text.write_text("甲：发言", encoding="utf8")
    path = directory / "meeting.json"
    meta = json.loads(path.read_text(encoding="utf8"))
    meta["file_source"] = "hidden-source"
    path.write_text(json.dumps(meta), encoding="utf8")
    original = path.read_bytes()
    try:
        opened = service.open_meeting(directory)
        assert opened["metadata"]["file_progress"]["committed_chunks"] == 1
        assert "hidden-source" not in repr(
            (events, opened, service.snapshot(), service.list_meetings())
        )
        assert not service.export_meeting()["success"]
        with pytest.raises(ValueError):
            service.rename_meeting("不可修改")
        assert text.read_text(encoding="utf8") == "甲：发言"
        assert path.read_bytes() == original
    finally:
        service.close()


def test_explicit_targets_and_unsupported_start_options(tmp_path, monkeypatch):
    service = DesktopService(tmp_path)
    root = tmp_path / "data/meetings"
    service.store = MeetingStore.create(root, "B")
    service.session_id = "new"
    router = Router(service)
    try:
        for method in (
            "meetings.rename",
            "meetings.content",
            "meetings.export",
            "summary.request",
            "chat.send",
            "chat.usage",
            "chat.list",
        ):
            with pytest.raises(ValueError, match="切换"):
                router.dispatch(method, {"meeting_id": "A", "title": "A", "question": "A"})
        with pytest.raises(ValueError, match="切换"):
            router.dispatch("session.stop", {"session_id": "old"})
        assert not service._stop.is_set()
        for options in ({"resume": {}}, {"participants": []}, {"participants": ["甲"]}):
            with pytest.raises(ValueError, match="不支持"):
                router.dispatch("session.start", options)
        assert len(list(root.iterdir())) == 1
        assert service.store.metadata["title"] == "B"
        calls = []
        monkeypatch.setattr(service.chat, "cancel", lambda *args: calls.append(args) or True)
        assert router.dispatch("chat.cancel", {"meeting_id": "A", "request_id": "1"})
        assert calls == [("A", "1")]
        target = service.store.metadata["id"]
        router.dispatch("meetings.rename", {"meeting_id": target, "title": "ok"})
        assert service.store.metadata["title"] == "ok"
        router.dispatch("session.stop", {"session_id": "new"})
        assert service._stop.is_set()
    finally:
        service.close()


def test_cancel_targets_and_switch_from_empty_store(tmp_path, monkeypatch):
    service = DesktopService(tmp_path)
    root = tmp_path / "data/meetings"
    service.store = MeetingStore.create(root, "A")
    old = service.store
    router = Router(service)
    calls = []
    monkeypatch.setattr(service.chat, "cancel", lambda *args: calls.append(args))
    try:
        for value in ({}, {"request_id": ""}, {"request_id": None}, {"request_id": "  "}):
            with pytest.raises(ValueError):
                router.dispatch("chat.cancel", {"meeting_id": "A", **value})
        assert not calls
        for value in (
            {"generation": 1},
            {"target": "recognition"},
            {"generation": True, "target": "recognition"},
        ):
            with pytest.raises(ValueError):
                router.dispatch("models.cancel", value)
        bad = root / "broken"
        bad.mkdir()
        with sqlite3.connect(bad / "meeting.sqlite3") as db:
            db.execute("CREATE TABLE meeting(id text)")
        db.close()
        service.summary_state = "A failed"
        with pytest.raises(ValueError):
            service.open_meeting(bad)
        assert service.store is old and service.store.metadata["title"] == "A"
        clean = MeetingStore.create(root, "B")
        directory = clean.directory
        clean.close()
        service.open_meeting(directory)
        assert service.snapshot()["summary_state"] == ""
        service.open_meeting(old.directory)
        assert service.store.metadata["title"] == "A"
    finally:
        service.close()


def test_eof_does_not_wait_for_device_query(tmp_path):
    from io import StringIO
    from threading import Event

    from livecaptions_backend.__main__ import serve

    entered, release, closed = Event(), Event(), Event()

    class Fake:
        def devices(self):
            entered.set()
            release.wait(5)
            return []

        def close(self):
            assert not release.is_set()
            closed.set()

    def lines():
        yield '{"id":1,"method":"devices.list"}'
        assert entered.wait(2)

    try:
        serve(lines(), StringIO(), tmp_path, service_factory=lambda *args, **kwargs: Fake())
        assert closed.is_set()
    finally:
        release.set()
