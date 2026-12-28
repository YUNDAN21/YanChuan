"""Ending a meeting releases the session while its final summary keeps draining."""

import sqlite3
import threading
import time

import pytest
from livecaptions_service import DesktopService
from livecaptions_service.config import MeetingSettings

from livecaptions_asr.results import Sentence, StreamEvent


def wait(predicate, timeout=3):
    deadline = time.monotonic() + timeout
    while not predicate():
        assert time.monotonic() < deadline
        time.sleep(0.01)


class Runtime:
    on_progress = None

    def runner(self, selection):
        return self

    def run(self, language, stop, cancel, on_events, on_state, **kwargs):
        on_state("recording")
        on_events([StreamEvent("sentence", sentence=Sentence(0, 0, 2, "会议内容。", (0,), "end"))])
        stop.wait(3)


class SlowSummary:
    model = "fixture"

    def __init__(self):
        self.entered, self.release = threading.Event(), threading.Event()

    def summarize(self, title, entries, previous):
        self.entered.set()
        assert self.release.wait(5)
        return f"{title} 总结"


@pytest.fixture
def setup(tmp_path):
    MeetingSettings("http://localhost/v1", "fake", "fixture").save(
        tmp_path / "data/meeting-settings.json"
    )
    events, client = [], SlowSummary()
    service = DesktopService(
        tmp_path, runtime=Runtime(), observer=events.append, client_factory=lambda _: client
    )
    yield service, events, client
    client.release.set()
    service.close()


def record(service, title):
    service.start(title=title)
    wait(lambda: service.state == "recording")
    directory = service.store.directory
    service.stop()
    assert service.wait(3)
    return directory


def test_next_meeting_starts_while_previous_summary_drains(setup):
    service, events, client = setup
    first = record(service, "第一场")
    assert client.entered.wait(3), "the final summary did not start"
    assert not service.active and service.state == "ended"
    service.start(title="第二场")
    wait(lambda: service.state == "recording")
    second = service.store.directory
    assert second != first and str(first) in service._background
    before = len(events)
    client.release.set()
    wait(lambda: str(first) not in service._background)
    # The finished background summary went to its own meeting, not to the one on screen.
    assert not [e for e in events[before:] if e.name == "summary.summary"]
    assert not service.store.summaries()
    service.stop()
    assert service.wait(3)
    reopened = service.open_meeting(first)
    assert reopened["summaries"][0]["text"] == "第一场 总结"


def test_reopening_a_draining_meeting_resumes_its_summary(setup):
    service, events, client = setup
    first = record(service, "第一场")
    assert client.entered.wait(3)
    service.start(title="第二场")
    wait(lambda: service.state == "recording")
    service.stop()
    assert service.wait(3)
    worker = service._background[str(first)][0]
    service.open_meeting(first)
    assert service.worker is worker and str(first) not in service._background
    assert any(e.name == "summary.busy" and e.payload is True for e in events[-2:])
    client.release.set()
    wait(lambda: any(e.name == "summary.summary" for e in events))
    wait(lambda: not worker.running)
    assert service.store.summaries()[0].text == "第一场 总结"
    assert service.store.metadata["summary_cursor"] == 1


def test_deleting_a_meeting_waits_for_its_summary(setup):
    service, _, client = setup
    first = record(service, "第一场")
    assert client.entered.wait(3)
    service.start(title="第二场")
    wait(lambda: service.state == "recording")
    with pytest.raises(RuntimeError, match="正在总结"):
        service.delete_meeting(first)
    client.release.set()
    wait(lambda: (entry := service._background.get(str(first))) is None or not entry[0].pending)
    service.delete_meeting(first)
    assert not first.exists()


def test_exit_waits_only_briefly_for_a_blocked_summary(setup, monkeypatch):
    from livecaptions_service import service as module

    service, _, client = setup
    monkeypatch.setattr(module, "SHUTDOWN_SUMMARY_SECONDS", 0.3)
    first = record(service, "第一场")
    assert client.entered.wait(3)
    started = time.monotonic()
    service.close()
    assert time.monotonic() - started < 2
    client.release.set()
    wait(lambda: str(first) not in service._background)
    with sqlite3.connect(first / "meeting.sqlite3") as db:
        assert db.execute("SELECT summary_cursor FROM meeting").fetchone()[0] == 0
        assert db.execute("SELECT COUNT(*) FROM summary").fetchone()[0] == 0


def test_finished_background_summary_closes_its_store_before_leaving(setup):
    service, _, client = setup
    first = record(service, "第一场")
    assert client.entered.wait(3)
    service.start(title="第二场")
    wait(lambda: service.state == "recording")
    store = service._background[str(first)][1]
    original_close = store.close

    def slow_close():
        time.sleep(0.3)  # widen the window between leaving the list and releasing the file
        original_close()

    store.close = slow_close
    client.release.set()
    wait(lambda: str(first) not in service._background)
    # The moment the entry is gone, a deletion must find the database already closed.
    with pytest.raises(sqlite3.ProgrammingError):
        store._db.execute("SELECT 1")


def test_reopened_meeting_snapshot_precedes_its_resumed_summary(setup):
    service, events, client = setup
    first = record(service, "第一场")
    assert client.entered.wait(3)
    service.start(title="第二场")
    wait(lambda: service.state == "recording")
    service.stop()
    assert service.wait(3)
    original = service._meeting

    def snapshot_while_summary_finishes():
        meeting = original()
        client.release.set()  # the resumed summary saves while the snapshot is published
        time.sleep(0.3)
        return meeting

    service._meeting = snapshot_while_summary_finishes
    service.open_meeting(first)
    service._meeting = original
    wait(lambda: any(e.name == "summary.summary" for e in events))
    names = [e.name for e in events]
    loaded = max(i for i, name in enumerate(names) if name == "meeting.loaded")
    assert names.index("summary.summary", loaded) > loaded


def test_second_close_does_not_wait_again(setup, monkeypatch):
    from livecaptions_service import service as module

    service, _, client = setup
    monkeypatch.setattr(module, "SHUTDOWN_SUMMARY_SECONDS", 0.5)
    record(service, "第一场")
    assert client.entered.wait(3)
    service.close()
    started = time.monotonic()
    service.close()
    assert time.monotonic() - started < 0.2


def test_failed_start_and_recording_cleanup_release_session(setup, monkeypatch):
    service, events, client = setup
    client.release.set()
    original = threading.Thread.start

    def fail(thread):
        if thread.name == "desktop-transcription":
            raise RuntimeError("thread creation")
        return original(thread)

    with monkeypatch.context() as patch:
        patch.setattr(threading.Thread, "start", fail)
        with pytest.raises(RuntimeError, match="thread creation"):
            service.start()
        assert service.wait(0) and service.store.metadata["status"] == "error"
    assert sum(e.name == "finished" for e in events) == 1
    service.start()
    wait(lambda: service.state == "recording")

    class Recording:
        def finish(self):
            pass

    def bad_metadata():
        raise sqlite3.OperationalError("metadata")

    service._recording = Recording()
    monkeypatch.setattr(service, "_emit_recording", bad_metadata)
    service.stop()
    assert service.wait(3)
    assert sum(e.name == "finished" for e in events) == 2
    record(service, "下一次")


@pytest.mark.parametrize("failure", ["factory", "worker"])
def test_summary_setup_failure_does_not_end_transcription(setup, monkeypatch, failure):
    service, events, client = setup
    original = threading.Thread.start

    def fail(thread):
        if thread.name == "meeting-summary":
            raise RuntimeError("worker failure")
        return original(thread)

    def broken(_):
        raise RuntimeError("fake")

    with monkeypatch.context() as patch:
        if failure == "factory":
            patch.setattr(service, "client_factory", broken)
        else:
            patch.setattr(threading.Thread, "start", fail)
        record(service, "正常记录")
        assert service.state == "ended" and service.worker is None
        assert service.store.last_entry == 1
        assert service.store.metadata["summary_cursor"] == 0
        errors = [e.payload for e in events if e.name == "summary.error"]
        assert len(errors) == 2 and "fake" not in str(errors)
    client.release.set()
    assert service.summarize_now()
    wait(lambda: service.store.metadata["summary_cursor"] == 1)
