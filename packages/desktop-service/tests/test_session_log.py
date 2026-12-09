"""Backend log records each session's lifecycle and recognition setup, never meeting text."""

from types import SimpleNamespace

import livecaptions_audio
import pytest
from livecaptions_meetings import ApiProfile
from livecaptions_service import DesktopService
from livecaptions_service.runtime import DesktopRuntime, cpu_threads

from livecaptions_asr.domain import ASRError
from livecaptions_asr.results import Sentence, StreamEvent


class Runtime:
    on_progress = None

    def __init__(self, failure=None):
        self.failure = failure

    def runner(self, selection):
        return self

    def run(self, language, stop, cancel, on_events, on_state, *, on_progress, on_warning=None):
        on_state("recording")
        on_events(
            [
                StreamEvent(
                    "sentence", sentence=Sentence(0, 0, 2, "机密议题。", (0,), "semantic_endpoint")
                )
            ]
        )
        if self.failure is not None:
            raise self.failure

    def close(self):
        pass


def test_session_start_and_end_are_logged_without_transcript(tmp_path, caplog):
    caplog.set_level("INFO", logger="livecaptions_service.service")
    service = DesktopService(tmp_path, runtime=Runtime())
    try:
        service.start(title="会议")
        assert service.wait(5)
    finally:
        service.close()
    assert "session started mode=meeting source=both language=auto" in caplog.text
    assert "session ended mode=meeting result=completed" in caplog.text
    assert "entries=1" in caplog.text
    assert "机密议题" not in caplog.text


def test_session_failure_is_logged_with_code_and_redacted_message(tmp_path, caplog):
    caplog.set_level("INFO", logger="livecaptions_service.service")
    failure = ASRError("capture_failed", "音频采集失败 key=local-secret")
    service = DesktopService(tmp_path, runtime=Runtime(failure))
    service.settings.api_profiles = [
        ApiProfile("test", "测试", "http://127.0.0.1:1/v1", "m", "local-secret")
    ]
    try:
        service.start(title="会议")
        assert service.wait(5)
    finally:
        service.close()
    assert "session failed mode=meeting code=capture_failed type=ASRError" in caplog.text
    assert "session ended mode=meeting result=error" in caplog.text
    assert "[redacted]" in caplog.text
    assert "local-secret" not in caplog.text


@pytest.mark.parametrize(
    ("logical", "threads"), [(None, 4), (4, 4), (8, 4), (12, 6), (16, 8), (64, 8)]
)
def test_cpu_threads_use_half_the_processors_between_four_and_eight(logical, threads, monkeypatch):
    monkeypatch.setattr("os.cpu_count", lambda: None)
    assert cpu_threads(logical) == threads


@pytest.mark.parametrize(("device", "threads"), [("cpu", 7), ("vulkan", 4)])
def test_recognizer_gets_cpu_threads_and_logs_its_setup(
    tmp_path, monkeypatch, caplog, device, threads
):
    from livecaptions_service import runtime as module

    import livecaptions_asr
    from livecaptions_asr.engines import native_qwen

    caplog.set_level("INFO", logger="livecaptions_service.runtime")
    monkeypatch.setattr(module, "local_asset", lambda *_: tmp_path / "model.gguf")
    monkeypatch.setattr(native_qwen, "NativeQwenEngine", lambda options, **_: options)
    monkeypatch.setattr(
        livecaptions_asr, "Recognizer", lambda engine: SimpleNamespace(options=engine)
    )
    runtime = DesktopRuntime(tmp_path, device=device)
    runtime.cpu_threads = 7
    assert runtime.recognizer().options.threads == threads
    assert f"device={device} threads={threads}" in caplog.text


def test_live_capture_keeps_its_backlog_in_a_temporary_spool(tmp_path, monkeypatch):
    created = []
    monkeypatch.setattr(
        livecaptions_audio, "WasapiRecording", lambda *args, **kwargs: created.append(kwargs)
    )
    runtime = DesktopRuntime(tmp_path)
    runtime._recognizer = object()
    runtime.runner(SimpleNamespace(source="system", microphone_id=None, system_id=None))
    assert not created  # the device is created only when the session opens capture
    runtime.runner(
        SimpleNamespace(source="system", microphone_id=None, system_id=None)
    ).capture_factory()
    assert isinstance(created[0]["backlog"], livecaptions_audio.PcmSpool)
