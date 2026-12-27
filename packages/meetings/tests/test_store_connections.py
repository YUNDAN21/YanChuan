import sqlite3
import threading

import pytest
from livecaptions_meetings import MeetingStore


def test_summary_validation_holds_write_transaction(tmp_path):
    first = MeetingStore.create(tmp_path, "会议")
    first.append("a", 0, 1, "甲")
    first.append("b", 1, 2, "乙")
    second = MeetingStore(first.directory)
    entries = first.entries()
    reached, release = threading.Event(), threading.Event()

    def gate(query):
        if query.startswith("INSERT INTO summary("):
            reached.set()
            release.wait(3)

    first._db.set_trace_callback(gate)
    thread = threading.Thread(target=first.save_summary, args=(entries, "全部", "test"))
    thread.start()
    try:
        assert reached.wait(3) and first._db.in_transaction
        second._db.execute("PRAGMA busy_timeout=0")
        with pytest.raises(sqlite3.OperationalError, match="locked"):
            second.save_summary(entries[:1], "竞争范围", "test")
    finally:
        release.set()
        thread.join(3)
    with pytest.raises(ValueError, match="进度"):
        second.save_summary(entries[:1], "旧范围", "test")
    assert second.metadata["summary_cursor"] == 2
    assert len(second.summaries()) == 1
    second.close()
    first.close()


def test_reference_uses_external_changes_without_mutating_old_snapshot(tmp_path):
    reader = MeetingStore.create(tmp_path, "会议")
    reader.append("a", 0, 1, "甲")
    old = reader.reference_snapshot()
    writer = MeetingStore(reader.directory)
    with writer._db:
        writer._db.execute("UPDATE transcript SET text='乙'")
    assert reader.reference_snapshot().chunks[0].text == "乙"
    assert old.chunks[0].text == "甲"
    writer.close()
    reader.close()


def test_active_chat_and_recording_survive_second_reader(tmp_path):
    from livecaptions_meetings import ChatCoordinator
    from livecaptions_meetings.recordings import MeetingRecording, plan_recording_retention
    from test_chat import Client, wait

    a = MeetingStore.create(tmp_path, "甲")
    b = MeetingStore.create(tmp_path, "乙")
    writer = MeetingRecording(a.directory, pytest.fail)
    writer.append_pcm(bytes(40))
    assert not plan_recording_retention(tmp_path, "none")
    writer.finish()
    assert len(plan_recording_retention(tmp_path, "none")) == 1
    first, second = ChatCoordinator(), ChatCoordinator()
    client = Client(block=True)
    snapshot = a.context_snapshot()
    with pytest.raises(ValueError):
        second.send(b.directory, snapshot, "错会", client)
    with pytest.raises(ValueError):
        second.send(a.directory, snapshot, "错引用", client, reference=b.reference_snapshot())
    assert not client.received
    first.send(a.directory, snapshot, "问题", client)
    try:
        assert client.entered.wait(3)
        assert second.list(a.directory)[-1].status == "pending"
        with pytest.raises(RuntimeError):
            second.send(a.directory, snapshot, "抢占", client)
    finally:
        client.release.set()
    wait(lambda: second.list(a.directory)[-1].status == "completed")
    first.close()
    second.close()
    a.close()
    b.close()


def test_edit_and_export_race(tmp_path):
    store = MeetingStore.create(tmp_path, "并发导出")
    old = store.append("a", 0, 1, "十万")
    other = MeetingStore(store.directory)
    with other._db:
        other._db.execute("UPDATE transcript SET text='一万'")
    with pytest.raises(ValueError):
        store.save_summary([old], "过期", "mock")
    entered, release = threading.Event(), threading.Event()
    write = store._render_exports

    def pause(names):
        entered.set()
        assert release.wait(4)
        write(names)

    store._render_exports = pause
    thread = threading.Thread(target=store.export)
    thread.start()
    assert entered.wait(2)
    append = threading.Thread(target=other.append, args=("b", 1, 2, "追加"))
    append.start()
    release.set()
    thread.join(4)
    append.join(4)
    content = (store.directory / "transcript.md").read_text("utf8")
    assert content.count("追加") == 1 and "一万" in content and "十万" not in content
    store.close()
    other.close()
