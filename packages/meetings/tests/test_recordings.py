import os
import struct
import wave
from pathlib import Path

import pytest
from livecaptions_meetings import MeetingStore, delete_meeting
from livecaptions_meetings.recordings import (
    MeetingRecording,
    apply_recording_retention,
    plan_recording_retention,
    recording_path,
    repair_recording,
    validate_retention,
)


def meeting(root, index):
    store = MeetingStore.create(root, f"会议 {index}")
    with store._db:
        store._db.execute(
            "UPDATE meeting SET started_at=?", (f"2026-12-09T{index:02}:00:00+00:00",)
        )
    store.append("one", 0, 1, "保留原文")
    writer = MeetingRecording(store.directory, lambda message: pytest.fail(message))
    writer.append_pcm(struct.pack("<160h", *range(160)))
    writer.finish()
    directory = store.directory
    store.close()
    return directory


@pytest.mark.parametrize(
    "mode,count,left", [("none", 10, 0), ("recent", 1, 1), ("recent", 999, 3), ("all", 10, 3)]
)
def test_retention_only_removes_recordings_and_orders_by_meeting_start(tmp_path, mode, count, left):
    directories = [meeting(tmp_path, i) for i in [3, 1, 2]]
    plan = plan_recording_retention(tmp_path, mode, count)
    assert len(plan) == 3 - left
    if mode == "recent" and count == 1:
        assert [item.started_at for item in plan] == [
            "2026-12-09T02:00:00+00:00",
            "2026-12-09T01:00:00+00:00",
        ]
    apply_recording_retention(tmp_path, mode, count)
    assert sum(recording_path(directory) is not None for directory in directories) == left
    for directory in directories:
        store = MeetingStore(directory)
        assert store.entries()[0].text == "保留原文"
        store.close()
        assert (directory / "transcript.md").is_file()


def test_active_older_recording_is_never_removed_and_delete_meeting_removes_audio(tmp_path):
    older, newer = meeting(tmp_path, 1), meeting(tmp_path, 2)
    assert not plan_recording_retention(tmp_path, "recent", 1, active_directories=[older])
    apply_recording_retention(tmp_path, "none", active_directories=[older])
    assert recording_path(older) and recording_path(newer) is None
    delete_meeting(tmp_path, older)
    assert not older.exists()


@pytest.mark.parametrize(
    "mode,count", [("bad", 10), ("recent", 0), ("recent", 1000), ("all", True), ("recent", 1.5)]
)
def test_retention_validation(mode, count):
    with pytest.raises(ValueError):
        validate_retention(mode, count)


def test_incremental_wav_and_recover_stale_header_after_partial_write(tmp_path):
    writer = MeetingRecording(tmp_path, lambda message: pytest.fail(message))
    assert recording_path(tmp_path) is None
    pcm = struct.pack("<16000h", *([1000] * 16000))
    writer.append_pcm(pcm)
    with wave.open(str(writer.path)) as source:
        assert source.getnframes() == 16000
    writer.finish()
    writer.finish()
    # The process can die between appending PCM and updating the WAV lengths.
    with writer.path.open("ab") as target:
        target.write(pcm + b"x")
    repair_recording(tmp_path)
    with wave.open(str(writer.path)) as source:
        assert source.getnframes() == 32000
        assert source.readframes(32000) == pcm * 2


@pytest.mark.parametrize("pcm", [b"", b"\x00\x20" * 160])
def test_repair_leaves_valid_recording_unchanged_without_write_access(tmp_path, monkeypatch, pcm):
    writer = MeetingRecording(tmp_path, lambda message: pytest.fail(message))
    writer.append_pcm(pcm)
    writer.finish()
    path = writer.path
    os.utime(path, ns=(1_700_000_000_000_000_000, 1_700_000_000_000_000_000))
    before = path.read_bytes()
    modified = path.stat().st_mtime_ns
    original_open = Path.open
    modes = []

    def read_only_open(self, mode="r", *args, **kwargs):
        if self == path:
            modes.append(mode)
            if any(flag in mode for flag in "wax+"):
                raise PermissionError("recording is shared for reading only")
        return original_open(self, mode, *args, **kwargs)

    monkeypatch.setattr(Path, "open", read_only_open)
    repair_recording(tmp_path)
    assert modes == ["rb"]
    assert path.stat().st_mtime_ns == modified
    assert path.read_bytes() == before


@pytest.mark.parametrize("offset", [4, 40])
def test_repair_corrects_each_stale_wav_length(tmp_path, offset):
    writer = MeetingRecording(tmp_path, lambda message: pytest.fail(message))
    pcm = b"\x00\x20" * 160
    writer.append_pcm(pcm)
    writer.finish()
    before = writer.path.read_bytes()
    with writer.path.open("r+b") as stream:
        stream.seek(offset)
        stream.write(struct.pack("<I", 0))
    repair_recording(tmp_path)
    assert writer.path.read_bytes() == before


def test_repair_truncates_half_sample_with_otherwise_correct_header(tmp_path):
    writer = MeetingRecording(tmp_path, lambda message: pytest.fail(message))
    writer.append_pcm(b"\x00\x20" * 160)
    writer.finish()
    before = writer.path.read_bytes()
    with writer.path.open("ab") as stream:
        stream.write(b"x")
    repair_recording(tmp_path)
    assert writer.path.read_bytes() == before


@pytest.mark.parametrize("offset", [0, 8, 20, 36])
def test_repair_rejects_invalid_header_without_changing_file(tmp_path, offset):
    writer = MeetingRecording(tmp_path, lambda message: pytest.fail(message))
    writer.append_pcm(b"\x00\x20" * 160)
    writer.finish()
    with writer.path.open("r+b") as stream:
        stream.seek(offset)
        stream.write(b"\xff")
    before = writer.path.read_bytes()
    with pytest.raises(ValueError, match="录音 WAV 文件头无效"):
        repair_recording(tmp_path)
    assert writer.path.read_bytes() == before


def test_write_error_is_reported_once_and_keeps_partial_audio(tmp_path):
    errors = []
    writer = MeetingRecording(tmp_path, errors.append)
    writer.append_pcm(b"\x00\x00" * 160)
    writer._file.close()  # simulate an unusable disk handle
    writer.append_pcm(b"\x00\x00" * 160)
    writer.append_pcm(b"\x00\x00" * 160)
    writer.finish()
    assert len(errors) == 1
    repair_recording(tmp_path)
    with wave.open(str(writer.path)) as source:
        assert source.getnframes() == 160


def test_process_termination_preserves_streamed_wav(tmp_path):
    import subprocess
    import sys

    code = """
import sys, time
from pathlib import Path
from livecaptions_meetings.recordings import MeetingRecording
try:
    writer = MeetingRecording(Path(sys.argv[1]), lambda message: None)
    for _ in range(10):
        writer.append_pcm(b'\\x00\\x20' * 16000)
    print('ready', flush=True)
    time.sleep(60)
except BaseException:
    sys.exit(1)
"""
    options = {"creationflags": subprocess.CREATE_NO_WINDOW} if sys.platform == "win32" else {}
    child = subprocess.Popen(
        [sys.executable, "-c", code, str(tmp_path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        **options,
    )
    try:
        assert child.stdout.readline().strip() == "ready"
    finally:
        child.terminate()
        child.wait(5)
    repair_recording(tmp_path)
    with wave.open(str(recording_path(tmp_path))) as source:
        assert source.getnframes() == 160000
        assert source.readframes(160000) == b"\x00\x20" * 160000
