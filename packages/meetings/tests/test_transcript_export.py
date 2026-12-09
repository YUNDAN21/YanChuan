from livecaptions_meetings import MeetingStore


def test_saving_a_summary_rewrites_only_summary_exports(tmp_path):
    store = MeetingStore.create(tmp_path, "部分导出")
    try:
        for index in range(5):
            store.append(f"k{index}", index, index + 1, f"第{index}句")
        written, original = [], store._write_exports

        def record(names):
            written.append(tuple(names))
            return original(names)

        store._write_exports = record
        batch = store.pending_batch(store.last_entry, max_chars=50)
        assert [entry.text for entry in batch] == ["第0句", "第1句"]
        summary = store.save_summary(batch, "前两句总结", "fixture")
        assert summary.text == "前两句总结" and store.last_summary() == summary
        assert written == [("summaries.md", "meeting.json")]
        assert "前两句总结" in (store.directory / "summaries.md").read_text("utf-8")
        assert [entry.text for entry in store.pending_batch(store.last_entry)] == [
            "第2句",
            "第3句",
            "第4句",
        ]
        store.export_error = "stale"
        store.save_summary(store.pending_batch(store.last_entry), "其余总结", "fixture")
        assert written[-1] == ("transcript.md", "summaries.md", "meeting.json")
        assert not store.export_error
    finally:
        store.close()


def test_locked_transcript_export_keeps_entries_and_heals_on_next_append(tmp_path):
    store = MeetingStore.create(tmp_path, "导出占用")
    try:
        transcript = store.directory / "transcript.md"
        assert store.append("one", 0, 1, "第一句")
        # A directory in place of the file makes both append and rewrite fail like a locked file.
        transcript.unlink()
        transcript.mkdir()
        second = store.append("two", 1, 2, "第二句")
        assert second is not None and second.id == 2
        assert store.export_error
        third = store.append("three", 2, 3, "第三句")
        assert third is not None and store.export_error
        assert [entry.text for entry in store.entries()] == ["第一句", "第二句", "第三句"]
        transcript.rmdir()
        assert store.append("four", 3, 4, "第四句")
        assert not store.export_error
        text = transcript.read_text("utf-8")
        assert all(line in text for line in ("第一句", "第二句", "第三句", "第四句"))
        assert store.append("five", 4, 5, "第五句")
        assert transcript.read_text("utf-8").count("第五句") == 1
    finally:
        store.close()
