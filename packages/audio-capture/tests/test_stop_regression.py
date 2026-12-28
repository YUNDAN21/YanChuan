"""Device stop remains responsive while the recognition consumer is occupied."""

import threading
from types import SimpleNamespace

import numpy as np
import pytest
from livecaptions_audio import wasapi
from livecaptions_audio.session import SessionRunner

from livecaptions_asr.domain import ASRError, AudioData


def test_timed_out_stop_is_not_retried_during_cleanup():
    calls, stop = [], threading.Event()

    class Capture:
        def start(self):
            stop.set()

        def heartbeat(self):
            pass

        def status(self):
            return {"state": "recording", "duration_seconds": 0}

        def request_stop(self):
            pass

        def stop(self):
            calls.append(1)
            raise ASRError("capture_unavailable", "音频设备结束超时。")

    stream = SimpleNamespace(closed=False, cancel=lambda: None)
    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: stream),
        lambda: None,
        Capture,
    )
    with pytest.raises(ASRError):
        runner.run("auto", stop, threading.Event(), lambda _: None, lambda _: None)
    assert calls == [1]


def test_thread_start_failure_does_not_keep_the_device_busy(monkeypatch):
    monkeypatch.setattr(wasapi, "_OWNERS", [])
    failed = wasapi.WasapiRecording("system", None, None, None)

    def unavailable():
        raise RuntimeError("can't start new thread")

    monkeypatch.setattr(failed.thread, "start", unavailable)
    with pytest.raises(RuntimeError):
        failed.start()
    assert wasapi._OWNERS == []


def test_new_recording_waits_for_unfinished_device_teardown(monkeypatch):
    monkeypatch.setattr(wasapi, "_OWNERS", [])
    stuck = wasapi.WasapiRecording("system", None, None, None)
    wasapi._OWNERS.append(stuck)
    fresh = wasapi.WasapiRecording("system", None, None, None)
    with pytest.raises(ASRError) as error:
        fresh.start()
    assert error.value.code == "capture_busy"
    assert not fresh.thread.is_alive()
    stuck.done_event.set()
    with wasapi._OWNERS_LOCK:
        wasapi._OWNERS[:] = [o for o in wasapi._OWNERS if not o.done_event.is_set()]
    assert wasapi._OWNERS == []


def test_stop_signals_device_while_inference_is_blocked():
    entered, release, stopped = threading.Event(), threading.Event(), threading.Event()
    stop = threading.Event()

    class Capture:
        def start(self):
            pass

        def heartbeat(self):
            pass

        def status(self):
            return {"state": "stopped" if stopped.is_set() else "recording", "duration_seconds": 1}

        def window(self, start, end):
            return AudioData.from_pcm16k(np.ones(round((end - start) * 16000), np.float32))

        def request_stop(self):
            stopped.set()

        def stop(self):
            stopped.set()

    class Stream:
        closed = False

        def feed(self, *args, **kwargs):
            entered.set()
            assert release.wait(3)
            return []

        def finish(self):
            self.closed = True
            return []

        def cancel(self):
            self.closed = True

    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: Stream()),
        lambda: None,
        Capture,
    )
    thread = threading.Thread(
        target=runner.run, args=("auto", stop, threading.Event(), lambda _: None, lambda _: None)
    )
    thread.start()
    try:
        assert entered.wait(2)
        stop.set()
        assert stopped.wait(1), "Device stop must not wait for inference"
    finally:
        release.set()
        thread.join(3)
    assert stopped.is_set()


@pytest.mark.parametrize("failure", ["busy", "control", "device"])
def test_runner_releases_unstarted_capture_without_waiting(monkeypatch, failure):
    capture = wasapi.WasapiRecording("system", None, None, None)
    monkeypatch.setattr(wasapi, "_OWNERS", [])
    if failure == "busy":
        wasapi._OWNERS.append(wasapi.WasapiRecording("system", None, None, None))
    else:

        def fail(*args):
            raise RuntimeError("start refused")

        if failure == "control":
            monkeypatch.setattr(threading.Thread, "start", fail)
        else:
            monkeypatch.setattr(capture.thread, "start", fail)
    monkeypatch.setattr(capture.done_event, "wait", lambda _: pytest.fail("waited"))
    cancelled = []
    stream = SimpleNamespace(closed=False, cancel=lambda: cancelled.append(True))
    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: stream),
        lambda: None,
        lambda: capture,
    )
    with pytest.raises((RuntimeError, ASRError), match="仍在释放|start refused"):
        runner.run("auto", threading.Event(), threading.Event(), lambda _: None, lambda _: None)
    assert cancelled == [True] and runner._capture is None and capture._close_requested


@pytest.mark.parametrize(("duration", "expected"), [(1.0049, 16078), (1.0051, 16082), (0.00002, 0)])
def test_stopped_capture_drains_exact_frames(duration, expected):
    capture = wasapi.WasapiRecording("system", None, None, None)
    capture.duration = duration
    capture.done_event.set()
    capture.start = lambda: None
    sizes = []
    stream = SimpleNamespace(
        closed=False,
        cancel=lambda: None,
        finish=list,
        feed=lambda pcm, **kw: sizes.append(len(pcm)) or [],
    )
    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: stream),
        lambda: None,
        lambda: capture,
    )
    runner.run("auto", threading.Event(), threading.Event(), lambda _: None, lambda _: None)
    assert sum(sizes) == expected
