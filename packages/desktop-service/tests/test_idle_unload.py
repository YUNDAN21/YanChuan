import threading
import time

import pytest
from livecaptions_service import DesktopService, ModelSettings
from livecaptions_service.runtime import DesktopRuntime


class Runtime:
    on_progress = None

    def __init__(self):
        self.loaded = False
        self.closes = 0
        self.entered = threading.Event()
        self.release = threading.Event()
        self.block_close = False
        self.recording = threading.Event()
        self.fail = False

    def runner(self, selection):
        self.loaded = True
        return self

    def run(self, language, stop, cancel, on_events, on_state, **kwargs):
        self.recording.set()
        on_state("recording")
        stop.wait(3)
        on_state("draining")
        if self.fail:
            raise RuntimeError("fixture failure")

    def close(self):
        self.entered.set()
        if self.block_close:
            assert self.release.wait(3)
        if self.loaded:
            self.closes += 1
            self.loaded = False


def finished(service, runtime, mode="captions", cancel=False):
    runtime.recording.clear()
    service.start(mode)
    assert runtime.recording.wait(2)
    service.stop(cancel=cancel)
    assert service.wait(3)


def wait_for(predicate):
    deadline = time.monotonic() + 3
    while not predicate():
        assert time.monotonic() < deadline
        time.sleep(0.005)


@pytest.mark.parametrize(
    "mode,fail,cancel",
    [("meeting", False, False), ("captions", True, False), ("captions", False, True)],
)
def test_idle_deadline_after_end_and_error(tmp_path, mode, fail, cancel):
    runtime = Runtime()
    runtime.fail = fail
    service = DesktopService(tmp_path, runtime=runtime, idle_unload_seconds=0.08)
    service.configure_schedule(5, False)
    try:
        finished(service, runtime, mode, cancel)
        assert runtime.closes == 0
        assert service.state == ("error" if fail else "ended")
        wait_for(lambda: runtime.closes == 1)
        assert not runtime.loaded
    finally:
        service.close()
    assert runtime.closes == 1


def test_start_cancels_even_an_expired_timer_waiting_for_control(tmp_path):
    runtime = Runtime()
    service = DesktopService(tmp_path, runtime=runtime, idle_unload_seconds=10)
    try:
        finished(service, runtime)
        timer = service._idle_timer
        with service._commands:
            callback = threading.Thread(target=service._idle_unload, args=(timer,))
            callback.start()
            service.start("captions")
        callback.join(2)
        assert not callback.is_alive() and runtime.closes == 0
        assert service._idle_timer is None
    finally:
        service.close()


@pytest.mark.parametrize("action", ["start", "exit", "switch"])
def test_unload_serializes_start_exit_and_model_switch(tmp_path, action):
    runtime = Runtime()
    runtime.block_close = True
    service = DesktopService(tmp_path, runtime=runtime, idle_unload_seconds=0.02)
    finished(service, runtime)
    assert runtime.entered.wait(2)
    completed = threading.Event()

    def next_action():
        if action == "start":
            service.start("captions")
        elif action == "exit":
            service.close()
        else:
            service.configure_models("qwen-0.6b", device="cpu")
        completed.set()

    thread = threading.Thread(target=next_action)
    thread.start()
    assert not completed.wait(0.03)
    runtime.release.set()
    assert completed.wait(2)
    thread.join(2)
    assert runtime.closes == 1
    service.close()


def test_switch_then_idle_unloads_new_model_and_keeps_device(tmp_path):
    runtime = DesktopRuntime(tmp_path, device="Vulkan0")
    closed = []

    class Model:
        def close(self):
            closed.append(True)

    runtime._recognizer = Model()
    service = DesktopService(tmp_path, runtime=runtime, idle_unload_seconds=0.02)
    try:
        runtime.configure_models(ModelSettings("qwen-1.7b", device="Vulkan0"))
        runtime._recognizer = Model()
        runtime._vad = object()
        runtime._endpoint = object()
        with service._lock:
            service._arm_idle_unload()
        wait_for(lambda: len(closed) == 2)
        assert runtime._recognizer is runtime._vad is runtime._endpoint is None
        assert runtime.device == "Vulkan0"
    finally:
        service.close()


@pytest.mark.parametrize("fail", [False, True])
def test_file_task_arms_idle_unload_without_opening_capture(tmp_path, fail):
    from types import SimpleNamespace

    class FileRuntime(Runtime):
        def recognizer(self):
            self.loaded = True
            return self

        def prepare(self, **kwargs):
            pass

        def transcribe_file(self, *args, **kwargs):
            if fail:
                raise RuntimeError("fixture file failure")
            return SimpleNamespace(semantic_sections=[])

        def runner(self, selection):
            pytest.fail("file tasks cannot create capture")

    audio = tmp_path / "public.wav"
    audio.write_bytes(b"file fixture")
    runtime = FileRuntime()
    service = DesktopService(tmp_path, runtime=runtime, idle_unload_seconds=0.02)
    service.configure_schedule(5, False)
    try:
        service.configure_recording_retention("all")
        service.start("file", file=audio)
        assert service.wait(3)
        wait_for(lambda: runtime.closes == 1)
        assert service._recording_info() is None
        assert service.state == ("error" if fail else "ended")
    finally:
        service.close()
