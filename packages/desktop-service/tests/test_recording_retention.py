import json
import struct
import threading
import wave

import pytest
from livecaptions_meetings import MeetingStore
from livecaptions_meetings.recordings import MeetingRecording
from livecaptions_service import DesktopService
from livecaptions_service.config import MeetingSettings


def test_defaults_legacy_and_settings_validation(tmp_path):
    path = tmp_path / "settings.json"
    path.write_text(json.dumps({"automatic_summary": False}), "utf-8")
    settings = MeetingSettings.load(path)
    assert settings.recording_retention == "none" and settings.recording_retention_count == 10
    for count in [1, 999]:
        MeetingSettings(recording_retention="recent", recording_retention_count=count).save(path)
        assert MeetingSettings.load(path).recording_retention_count == count
    for count in [0, 1000, True, 1.2, "10"]:
        with pytest.raises(ValueError):
            MeetingSettings(recording_retention_count=count)


def add_recording(root):
    store = MeetingStore.create(root / "data/meetings", "公开测试")
    writer = MeetingRecording(store.directory, lambda message: pytest.fail(message))
    writer.append_pcm(b"\x00\x00" * 16000)
    writer.finish()
    directory = store.directory
    store.close()
    return directory


def test_preview_confirmation_stale_plan_and_cancel_do_not_save(tmp_path):
    older = add_recording(tmp_path)
    newer = add_recording(tmp_path)
    service = DesktopService(tmp_path)
    try:
        service.configure_recording_retention("all")
        preview = service.preview_recording_retention("recent", 1)
        assert preview["deletion_count"] == 1 and preview["total_bytes"] == 32044
        assert service.settings.recording_retention == "all"
        assert (older / "recording.wav").is_file()  # closing/cancelling editor does nothing
        with pytest.raises(ValueError):
            service.configure_recording_retention("recent", 1)
        with (older / "recording.wav").open("ab") as target:
            target.write(b"\x00\x00")
        with pytest.raises(ValueError):
            service.configure_recording_retention("recent", 1, confirmation=preview["token"])
        assert service.settings.recording_retention == "all"
        preview = service.preview_recording_retention("recent", 1)
        service.configure_recording_retention("recent", 1, confirmation=preview["token"])
        assert not (older / "recording.wav").exists()
        assert (newer / "recording.wav").exists()
        service.open_meeting(newer)
        assert service.snapshot()["meeting"]["recording_path"] == str(newer / "recording.wav")
        preview = service.preview_recording_retention("none")
        service.configure_recording_retention("none", confirmation=preview["token"])
        assert service.snapshot()["meeting"]["recording_path"] is None
        assert (newer / "meeting.sqlite3").exists()
    finally:
        service.close()


class RecordingRuntime:
    on_progress = None

    def runner(self, selection, *, recording=None):
        self.recording = recording
        return self

    def run(self, language, stop, cancel, on_events, on_state, **kwargs):
        on_state("recording")
        if self.recording:
            self.recording.append_pcm(struct.pack("<160h", *range(160)))


def test_only_live_meetings_record_and_startup_repairs_partial_file(tmp_path):
    runtime = RecordingRuntime()
    service = DesktopService(tmp_path, runtime=runtime)
    service.configure_schedule(5, False)
    try:
        service.configure_recording_retention("all")
        service.start("meeting")
        assert service.wait(3)
        path = service.snapshot()["meeting"]["recording_path"]
        assert path
        assert "recording.wav" not in service.meeting_content()["text"]
        assert "recording_path" not in (service.store.directory / "meeting.json").read_text("utf-8")
        service.start("captions")
        assert service.wait(3)
        assert runtime.recording is None
    finally:
        service.close()
    with open(path, "ab") as target:
        target.write(b"\x00\x00" * 160)
    service = DesktopService(tmp_path, runtime=runtime)
    try:
        with wave.open(path) as source:
            assert source.getnframes() == 320
    finally:
        service.close()


def test_stop_timeout_preserves_late_pcm_and_defers_cleanup(tmp_path, monkeypatch):
    import livecaptions_audio
    from livecaptions_service.runtime import DesktopRuntime, InputSelection

    older = add_recording(tmp_path)
    release = threading.Event()

    class DelayedDevice:
        def __init__(self, *args, backlog, **kwargs):
            self.done_event = threading.Event()
            self.thread = threading.Thread(target=self.drain, args=(backlog,))

        def drain(self, backlog):
            try:
                if release.wait(5):
                    backlog.recording.append_pcm(b"\x05\x00" * 80)
            finally:
                backlog.close()
                self.done_event.set()

    monkeypatch.setattr(livecaptions_audio, "WasapiRecording", DelayedDevice)

    class DelayedCapture(RecordingRuntime):
        def run(self, *args, **kwargs):
            super().run(*args, **kwargs)
            runtime = DesktopRuntime(tmp_path)
            monkeypatch.setattr(runtime, "recognizer", lambda: None)
            runner = runtime.runner(InputSelection(), recording=self.recording)
            self.device = runner.capture_factory()
            self.device.thread.start()
            raise TimeoutError("stop timed out")

    runtime = DelayedCapture()
    service = DesktopService(tmp_path, runtime=runtime)
    service.configure_schedule(5, False)
    try:
        service.configure_recording_retention("recent", 1)
        service.start("meeting")
        assert service.wait(3)
        assert (older / "recording.wav").exists()
        release.set()
        runtime.device.thread.join(3)
        assert runtime.device.done_event.is_set()
        assert not runtime.recording.capture_active()
        with wave.open(str(runtime.recording.path)) as wav:
            assert wav.getnframes() == 240
            wav.setpos(160)
            assert wav.readframes(80) == b"\x05\x00" * 80
    finally:
        release.set()
        service.close()


def test_completed_capture_is_idle_before_its_thread_returns(tmp_path):
    from livecaptions_service._recordings import SessionRecording

    recording = SessionRecording(tmp_path, pytest.fail)
    recording.capture_thread = threading.current_thread()
    recording.capture_done = threading.Event()
    assert recording.capture_active()
    recording.capture_done.set()
    assert not recording.capture_active()


def test_active_recording_protected_during_setting_change_and_not_silently_deleted(tmp_path):
    entered, release = threading.Event(), threading.Event()

    class Slow(RecordingRuntime):
        def run(self, *args, **kwargs):
            super().run(*args, **kwargs)
            entered.set()
            assert release.wait(3)

    service = DesktopService(tmp_path, runtime=Slow())
    service.configure_schedule(5, False)
    try:
        service.configure_recording_retention("all")
        service.start()
        assert entered.wait(2)
        path = service._recording.path
        assert service.snapshot()["meeting"]["recording_path"] == str(path)
        preview = service.preview_recording_retention("none")
        assert preview["deletion_count"] == 0
        service.configure_recording_retention("none", confirmation=preview["token"])
        assert path.exists()
        release.set()
        assert service.wait(3)
        assert path.exists()
        preview = service.preview_recording_retention("none")
        assert preview["deletion_count"] == 1
        service.configure_recording_retention("none", confirmation=preview["token"])
        assert not path.exists()
    finally:
        release.set()
        service.close()


def test_recording_disk_failure_emits_one_error_without_failing_session(tmp_path, monkeypatch):
    from pathlib import Path

    original = Path.open

    def denied(path, *args, **kwargs):
        if path.name == "recording.wav" and args and args[0] == "xb":
            raise PermissionError("fixture disk unavailable")
        return original(path, *args, **kwargs)

    class Repeated(RecordingRuntime):
        def run(self, *args, **kwargs):
            for _ in range(3):
                super().run(*args, **kwargs)

    events = []
    service = DesktopService(tmp_path, runtime=Repeated(), observer=events.append)
    service.configure_schedule(5, False)
    service.configure_recording_retention("all")
    monkeypatch.setattr(Path, "open", denied)
    try:
        service.start()
        assert service.wait(3)
        assert service.state == "ended"
        assert len([event for event in events if event.name == "error"]) == 1
    finally:
        service.close()


def test_settings_cleanup_never_expands_the_confirmed_deletion_plan(tmp_path, monkeypatch):
    older, newer = add_recording(tmp_path), add_recording(tmp_path)
    service = DesktopService(tmp_path)
    try:
        service.configure_recording_retention("all")
        preview = service.preview_recording_retention("recent", 1)
        assert preview["deletion_count"] == 1
        save = service._save_settings

        def concurrent_file(settings):
            save(settings)
            add_recording(tmp_path)  # a file first appears after the preview was checked

        monkeypatch.setattr(service, "_save_settings", concurrent_file)
        service.configure_recording_retention("recent", 1, confirmation=preview["token"])
        assert not (older / "recording.wav").exists()
        assert (newer / "recording.wav").exists()  # absent from the approved plan
    finally:
        service.close()
