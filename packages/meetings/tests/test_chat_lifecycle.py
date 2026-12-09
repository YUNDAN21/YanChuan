import sqlite3
import threading

import pytest
from livecaptions_meetings import ChatCoordinator, MeetingStore
from livecaptions_meetings.chat import ChatHistory
from livecaptions_meetings.chat_context import ChatContextStore
from test_chat import Client, wait
from test_chat_compression import Compressor, seed


def test_progress_updates_carry_activity_without_resending_history(tmp_path):
    store = MeetingStore.create(tmp_path, "进度")
    updates, activities, release = [], [], threading.Event()
    coordinator = ChatCoordinator(on_update=updates.append, on_activity=activities.append)

    def answer(messages, cancel, progress):
        progress("正在搜索会议原文…")
        assert release.wait(3)
        return "回答"

    try:
        request = coordinator.send(
            store.directory, store.context_snapshot(), "问题", Client(), answer=answer
        )
        wait(lambda: bool(activities))
        assert activities[0] == {
            "meeting_id": store.metadata["id"],
            "request_id": request["request_id"],
            "activity": "正在搜索会议原文…",
        }
        published = len(updates)
        release.set()
        wait(lambda: not coordinator._workers)
        # Progress never resent the history; only the start and the final state did.
        assert published == 1
        assert [m["status"] for m in updates[-1]["messages"]] == ["completed", "completed"]
    finally:
        release.set()
        coordinator.close()
        store.close()


@pytest.mark.parametrize("kind", ["answer", "compression"])
def test_unsaved_result_releases_meeting_and_recovers_pending_row(tmp_path, monkeypatch, kind):
    store = MeetingStore.create(tmp_path, "写库失败")
    updates = []
    coordinator = ChatCoordinator(on_update=updates.append)
    owner = ChatContextStore if kind == "compression" else ChatHistory
    original, failures = owner.finish, []

    def fail_once(self, *args, **kwargs):
        if not failures:
            failures.append(args[0])
            raise sqlite3.OperationalError("disk I/O error")
        return original(self, *args, **kwargs)

    if kind == "compression":
        seed(store.directory)

    def submit():
        if kind == "compression":
            return coordinator.compress(store.directory, store.metadata["id"], Compressor())
        return coordinator.send(store.directory, store.context_snapshot(), "问题", Client())

    def state():
        if kind == "compression":
            return coordinator.context(store.directory)["status"]
        return coordinator.list(store.directory)[-1].status

    monkeypatch.setattr(owner, "finish", fail_once)
    try:
        request = submit()
        wait(lambda: not coordinator._workers)
        assert failures == [request["request_id"]]
        assert store.metadata["id"] not in coordinator._active
        published = updates[-1]
        if kind == "compression":
            assert published["context"]["status"] == "interrupted"
        else:
            assistant = [m for m in published["messages"] if m["role"] == "assistant"][-1]
            assert assistant["status"] == "failed" and assistant["error"]
        # The next access recovers the orphaned row instead of leaving the meeting busy.
        assert state() == "interrupted"
        submit()
        wait(lambda: not coordinator._workers)
        assert state() == "completed"
    finally:
        coordinator.close()
        store.close()


@pytest.mark.parametrize("kind", ["answer", "compression"])
def test_thread_start_failure_releases_request_and_allows_retry(tmp_path, monkeypatch, kind):
    store = MeetingStore.create(tmp_path, "启动失败")
    coordinator = ChatCoordinator()
    if kind == "compression":
        seed(store.directory)

    def submit():
        if kind == "compression":
            return coordinator.compress(store.directory, store.metadata["id"], Compressor())
        return coordinator.send(store.directory, store.context_snapshot(), "问题", Client())

    def unavailable(thread):
        raise RuntimeError("cannot start thread")

    try:
        with monkeypatch.context() as patch:
            patch.setattr(threading.Thread, "start", unavailable)
            with pytest.raises(RuntimeError, match="cannot start thread"):
                submit()
        assert not coordinator.cancel(store.metadata["id"])
        assert not coordinator._workers
        state = (
            coordinator.context(store.directory)["status"]
            if kind == "compression"
            else coordinator.list(store.directory)[-1].status
        )
        assert state == "failed"
        submit()
        wait(lambda: not coordinator._workers)
        state = (
            coordinator.context(store.directory)["status"]
            if kind == "compression"
            else coordinator.list(store.directory)[-1].status
        )
        assert state == "completed"
    finally:
        coordinator.close()
        store.close()


def test_cancelled_compression_cannot_finish_a_new_answer(tmp_path):
    store = MeetingStore.create(tmp_path, "任务归属")
    original = seed(store.directory)
    compressor, answer = Compressor(block=True), Client(block=True)
    coordinator = ChatCoordinator()
    try:
        old = coordinator.compress(store.directory, store.metadata["id"], compressor)
        assert compressor.entered.wait(2)
        assert coordinator.cancel(store.metadata["id"], old["request_id"])
        current = coordinator.send(store.directory, store.context_snapshot(), "追问", answer)
        assert answer.entered.wait(2)
        compressor.release.set()
        wait(lambda: old["request_id"] not in coordinator._workers)
        assert coordinator.list(store.directory)[-1].status == "pending"
        assert not coordinator.context(store.directory)["summary"]
        assert not coordinator.cancel(store.metadata["id"], old["request_id"])
        answer.release.set()
        wait(lambda: current["request_id"] not in coordinator._workers)
        records = coordinator.list(store.directory)
        assert records[: len(original)] == original
        assert records[-1].status == "completed"
        assert coordinator.context(store.directory)["status"] == "cancelled"
    finally:
        compressor.release.set()
        answer.release.set()
        coordinator.close()
        store.close()


@pytest.mark.parametrize("kind", ["answer", "compression"])
def test_deadline_unblocks_retry_and_drops_late_result(tmp_path, kind):
    store = MeetingStore.create(tmp_path, "超时")
    coordinator = ChatCoordinator(task_timeout=0.08)
    blocked = Compressor(block=True) if kind == "compression" else Client(block=True)
    if kind == "compression":
        seed(store.directory)
    try:
        if kind == "compression":
            request = coordinator.compress(store.directory, store.metadata["id"], blocked)
            wait(lambda: coordinator.context(store.directory)["status"] == "failed")
            assert not coordinator.context(store.directory)["summary"]
        else:
            request = coordinator.send(store.directory, store.context_snapshot(), "问题", blocked)
            wait(lambda: coordinator.list(store.directory)[-1].status == "failed")
            assert "超时" in coordinator.list(store.directory)[-1].error
        newer = coordinator.send(store.directory, store.context_snapshot(), "重试", Client())
        wait(lambda: newer["request_id"] not in coordinator._workers)
        blocked.release.set()
        wait(lambda: request["request_id"] not in coordinator._workers)
        assert coordinator.list(store.directory)[-1].status == "completed"
    finally:
        blocked.release.set()
        coordinator.close()
        store.close()
