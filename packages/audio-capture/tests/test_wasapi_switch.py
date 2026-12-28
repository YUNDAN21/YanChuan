"""Device transitions with synthetic callbacks only: no hardware capture or playback."""

import threading
import time
import weakref
from types import SimpleNamespace

import numpy as np
import pytest
from livecaptions_audio import PcmSpool, WasapiRecording, wasapi
from livecaptions_audio.mixer import CapturedBlock, mix_samples

from livecaptions_asr.domain import ASRError


class Stream:
    def __init__(self, owner, kind, callback):
        self.owner, self.kind, self.callback = owner, kind, callback
        self.closed = self.stopped = False

    def start_stream(self):
        self.owner.operations.append(("start", self.kind, threading.get_ident()))
        if self.kind == self.owner.block_kind:
            self.owner.opening.set()
            assert self.owner.release.wait(3)
        if self.kind == self.owner.fail_kind:
            raise OSError("device denied")

    def stop_stream(self):
        self.owner.operations.append(("stop", self.kind, threading.get_ident()))
        self.stopped = True

    def close(self):
        self.owner.operations.append(("close", self.kind, threading.get_ident()))
        self.closed = True

    def emit(self, value, seconds=0.1):
        pcm = np.full(round(seconds * 16000), value, dtype=np.float32)
        self.callback(pcm.tobytes(), len(pcm), {}, 0)


@pytest.fixture
def devices(monkeypatch):
    class Audio:
        def __init__(self):
            self.streams, self.operations = [], []
            self.fail_kind = self.block_kind = None
            self.opening, self.release = threading.Event(), threading.Event()
            self.terminated = False
            self.clock = 100.0
            self.available = [
                {"kind": kind, "id": str(i), "default": True, "sample_rate": 16000, "channels": 1}
                for i, kind in enumerate(("microphone", "system"))
            ]

        def open(self, **params):
            kind = ("microphone", "system")[params["input_device_index"]]
            self.operations.append(("open", kind, threading.get_ident()))
            stream = Stream(self, kind, params["stream_callback"])
            self.streams.append(stream)
            return stream

        def terminate(self):
            self.operations.append(("terminate", "", threading.get_ident()))
            self.terminated = True

        def latest(self, kind):
            return next(s for s in reversed(self.streams) if s.kind == kind)

    audio = Audio()
    module = SimpleNamespace(PyAudio=lambda: audio, paFloat32=1, paComplete=2, paContinue=3)
    monkeypatch.setattr(wasapi, "_pyaudio", lambda: module)
    monkeypatch.setattr(wasapi, "_devices", lambda *_: audio.available)
    monkeypatch.setattr(wasapi, "perf_counter", lambda: audio.clock)
    return audio


def test_switch_preserves_timeline_pcm_gain_and_single_owner(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    try:
        devices.clock = 100.1
        devices.latest("system").emit(0.8)
        np.testing.assert_allclose(capture.window(0, 0.1).samples, 0.8, atol=1e-6)
        assert [s.kind for s in devices.streams] == ["system"]  # unopened mic stays off
        origin = capture.started
        assert capture.set_source("both").result(3) == "both"
        assert not devices.latest("system").stopped  # retained input never restarts
        devices.clock = 100.2
        devices.latest("system").emit(0.8)
        devices.latest("microphone").emit(0.4)
        np.testing.assert_allclose(capture.window(0.11, 0.19).samples, 0.6, atol=1e-6)
        assert capture.set_source("microphone").result(3) == "microphone"
        assert devices.latest("system").closed
        devices.clock = 100.3
        devices.latest("microphone").emit(0.4)
        devices.latest("system").emit(1)  # late callback from a retired input is ignored
        np.testing.assert_allclose(capture.window(0.21, 0.29).samples, 0.4, atol=1e-6)
        for source in ("system", "both", "microphone", "system"):
            assert capture.set_source(source).result(3) == source
        assert len(capture._tracks) == 2
        assert capture.started == origin
        assert capture.status()["duration_seconds"] == 0.3
        # Reading earlier PCM after several transitions gives the same amplitudes.
        np.testing.assert_allclose(capture.window(0, 0.1).samples, 0.8, atol=1e-6)
    finally:
        capture.stop()
    assert all(s.closed for s in devices.streams)
    assert devices.terminated
    assert {op[2] for op in devices.operations} == {capture.thread.ident}
    with pytest.raises(RuntimeError, match="正在采集"):
        capture.set_source("both")


def test_failed_new_input_keeps_existing_capture_and_allows_retry(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    try:
        devices.fail_kind = "microphone"
        with pytest.raises(Exception, match="device denied"):
            capture.set_source("both").result(3)
        assert capture.source == "system" and capture.error is None
        assert devices.latest("microphone").closed
        assert not devices.latest("system").closed
        devices.fail_kind = None
        assert capture.set_source("both").result(3) == "both"
    finally:
        capture.stop()


def test_stop_while_device_opens_settles_every_request(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    devices.block_kind = "microphone"
    first = capture.set_source("both")
    assert devices.opening.wait(3)
    second = capture.set_source("microphone")
    try:
        capture.stop_event.set()
    finally:
        devices.release.set()
        capture.stop()
    for request in (first, second):
        with pytest.raises(Exception, match="结束"):
            request.result(1)
    assert capture.source == "system"
    assert all(s.closed for s in devices.streams)


def test_stop_signal_freezes_duration_and_rejects_late_callbacks(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    devices.clock = 100.1
    devices.latest("system").emit(0.8)
    capture.request_stop()
    devices.clock = 110
    devices.latest("system").emit(1)
    capture.request_stop()
    capture.stop()
    assert capture.duration == pytest.approx(0.1)
    assert sum(len(track) for track in capture._tracks) == 1
    assert all(s.closed for s in devices.streams)


@pytest.mark.parametrize("delay", [4.5, 100.0])
def test_switch_cannot_extend_archive_after_stop(devices, tmp_path, delay):
    spool = PcmSpool(tmp_path)
    capture = WasapiRecording("system", None, None, None, archive=spool)
    capture.start()
    devices.block_kind = "microphone"
    change = capture.set_source("both")
    assert devices.opening.wait(3)
    try:
        devices.clock = 100.5
        devices.latest("system").emit(0.25, 0.5)
        capture.request_stop()
        devices.clock += delay
    finally:
        devices.release.set()
    try:
        capture.stop()
        with pytest.raises(ASRError, match="结束"):
            change.result(1)
        assert capture.duration == spool.duration == 0.5
        np.testing.assert_allclose(spool.samples(0, 0.5), 0.25, atol=1e-4)
    finally:
        spool.close()


def test_stop_error_still_drains_other_input_and_persists_tail(devices, tmp_path):
    spool = PcmSpool(tmp_path)
    capture = WasapiRecording("both", None, None, None, archive=spool)
    capture.start()
    devices.clock = 100.1
    devices.latest("system").emit(0.25)

    def failed_stop():
        raise OSError("stop failed")

    devices.latest("microphone").stop_stream = failed_stop
    try:
        with pytest.raises(ASRError, match="stop failed"):
            capture.stop()
        assert devices.latest("system").stopped
        assert all(s.closed for s in devices.streams)
        assert spool.duration == pytest.approx(0.1)
    finally:
        spool.close()


def test_stopped_recording_releases_ownership_but_stays_readable_until_close(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    devices.clock = 100.1
    devices.latest("system").emit(0.8)
    block = weakref.ref(capture._tracks[1][0].samples)
    capture.stop()
    capture.thread.join(3)
    assert capture not in wasapi._OWNERS
    np.testing.assert_allclose(capture.window(0, 0.1).samples, 0.8, atol=1e-6)
    capture.close()
    capture.close()
    assert block() is None
    assert not any(capture._tracks)


def test_close_keeps_buffers_and_ownership_until_device_teardown_finishes(devices):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    try:
        devices.clock = 100.1
        devices.latest("system").emit(0.8)
        capture.close()
        assert capture in wasapi._OWNERS
        assert sum(len(track) for track in capture._tracks) == 1
        fresh = WasapiRecording("system", None, None, None)
        with pytest.raises(ASRError) as error:
            fresh.start()
        assert error.value.code == "capture_busy"
    finally:
        capture.stop()
        capture.thread.join(3)
        assert not any(capture._tracks)  # the earlier close is honored after teardown
        capture.close()
    assert capture not in wasapi._OWNERS
    assert not any(capture._tracks)


def test_stop_before_start_never_opens_devices(devices):
    capture = WasapiRecording("both", None, None, None)
    capture.request_stop()
    capture.start()
    capture.stop()
    assert not devices.streams


def test_stop_during_input_open_does_not_start_new_input(devices, monkeypatch):
    capture = WasapiRecording("system", None, None, None)
    capture.start()
    entered, release = threading.Event(), threading.Event()
    original_open = devices.open

    def slow_open(**params):
        stream = original_open(**params)
        entered.set()
        assert release.wait(3)
        return stream

    monkeypatch.setattr(devices, "open", slow_open)
    request = capture.set_source("both")
    try:
        assert entered.wait(2)
        capture.request_stop()
    finally:
        release.set()
        capture.stop()
    with pytest.raises(Exception, match="结束"):
        request.result(1)
    assert ("start", "microphone") not in [(op[0], op[1]) for op in devices.operations]
    assert all(s.closed for s in devices.streams)


def test_new_callback_does_not_rewrite_before_switch_and_disabled_buffers_expire(devices):
    capture = WasapiRecording("system", None, None, None, buffer_seconds=2)
    capture.start()
    try:
        devices.clock = 100.1
        devices.latest("system").emit(0.8)
        devices.clock = 100.15
        capture.set_source("microphone").result(3)
        devices.clock = 100.2
        devices.latest("microphone").emit(0.4, seconds=0.2)
        np.testing.assert_allclose(capture.window(0, 0.1).samples, 0.8, atol=1e-6)
        np.testing.assert_allclose(capture.window(0.1, 0.14).samples, 0, atol=1e-6)
        np.testing.assert_allclose(capture.window(0.16, 0.19).samples, 0.4, atol=1e-6)
        devices.clock = 104
        devices.latest("microphone").emit(0.4)
        assert len(capture._source_tracks["system"]) == 0
        assert len(capture._source_tracks["microphone"]) == 1
    finally:
        capture.stop()


def test_backlog_spool_serves_audio_older_than_the_buffer_until_closed(devices, tmp_path):
    spool = PcmSpool(tmp_path)
    capture = WasapiRecording("system", None, None, None, buffer_seconds=3, backlog=spool)
    capture.start()
    try:
        for second in range(1, 6):
            devices.clock = 100 + second
            devices.latest("system").emit(second / 10, seconds=1.0)
            deadline = time.monotonic() + 3
            while spool.duration < second - 0.25:
                assert time.monotonic() < deadline
                time.sleep(0.005)
        assert not capture.status()["saved_audio"]  # a transient spool is not a recording
        # 0-1 s left the 3 s memory buffer long ago; it is read back from the spool.
        np.testing.assert_allclose(capture.window(0, 1).samples, 0.1, atol=1e-4)
    finally:
        capture.stop()
    np.testing.assert_allclose(capture.window(1, 2).samples, 0.2, atol=1e-4)
    np.testing.assert_allclose(capture.window(4, 5).samples, 0.5, atol=1e-4)
    capture.close()
    assert not list(tmp_path.iterdir())
    with pytest.raises(ASRError) as error:
        capture.window(0, 1)
    assert error.value.code == "capture_backlog"


def test_invalid_or_missing_source_does_not_replace_selected_input(devices):
    capture = WasapiRecording("system", "missing-mic", None, None)
    capture.start()
    try:
        with pytest.raises(ValueError):
            capture.set_source("unknown")
        with pytest.raises(Exception, match="麦克风"):
            capture.set_source("microphone").result(3)
        assert capture.source == "system" and capture.status()["state"] == "recording"
        count = len(devices.streams)
        capture.set_source("system").result(3)
        assert len(devices.streams) == count
    finally:
        capture.stop()


def test_active_mix_counts_sources_at_each_sample_including_silent_source():
    samples = lambda value: np.full(1600, value, dtype=np.float32)
    tracks = [
        [CapturedBlock(0, 16000, samples(0.8)), CapturedBlock(0.1, 16000, samples(0.8))],
        [CapturedBlock(0.1, 16000, samples(0))],
    ]
    actual = mix_samples(tracks, 0.2, active_gain=True)
    np.testing.assert_allclose(actual[:1600], 0.8)
    np.testing.assert_allclose(actual[1600:], 0.4)


def test_recording_tee_receives_same_mixed_timeline_across_source_switch(devices, tmp_path):
    from livecaptions_audio.recording import RecordingBacklog

    class Recording:
        pcm = b""

        def append_pcm(self, pcm):
            self.pcm += pcm

        def finish(self):
            pass

    writer = Recording()
    spool = PcmSpool(tmp_path)
    capture = WasapiRecording("system", None, None, None, backlog=RecordingBacklog(spool, writer))
    capture.start()
    try:
        devices.clock = 100.1
        devices.latest("system").emit(0.8)
        capture.set_source("both").result(3)
        devices.clock = 100.2
        devices.latest("system").emit(0.8)
        devices.latest("microphone").emit(0.4)
        capture.set_source("microphone").result(3)
        devices.clock = 100.3
        devices.latest("microphone").emit(0.4)
        capture.stop()
        saved = np.frombuffer(writer.pcm, "<i2").astype(np.float32) / 32768
        np.testing.assert_array_equal(saved, spool.samples(0, 0.3))
        np.testing.assert_allclose(saved[:1600], 0.8, atol=1e-4)
        np.testing.assert_allclose(saved[1600:3200], 0.6, atol=1e-4)
        np.testing.assert_allclose(saved[3200:], 0.4, atol=1e-4)
    finally:
        capture.close()


def test_stop_timeout_leaves_recording_open_for_delayed_tail(devices, monkeypatch):
    from livecaptions_audio.recording import RecordingBacklog
    from livecaptions_audio.session import SessionRunner

    events = []
    spool = SimpleNamespace(append=lambda _: None, finish=lambda: None,
                            close=lambda: events.append("close"))
    writer = SimpleNamespace(append_pcm=lambda pcm: events.append(len(pcm)),
                             finish=lambda: events.append("finish"))
    capture = WasapiRecording("system", None, None, None, backlog=RecordingBacklog(spool, writer))
    stop = threading.Event()
    cancelled = []
    stream = SimpleNamespace(closed=False, cancel=lambda: cancelled.append(True))
    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: stream),
        lambda: None,
        lambda: capture,
    )

    def on_state(state):
        if state == "recording":
            devices.block_kind = "microphone"
            capture.set_source("both")
            assert devices.opening.wait(3)
            devices.clock += 0.1
            devices.latest("system").emit(0.25)
            stop.set()

    monkeypatch.setattr(capture.done_event, "wait", lambda _: False)
    try:
        with pytest.raises(ASRError, match="结束超时"):
            runner.run("auto", stop, threading.Event(), lambda _: None, on_state)
        assert cancelled == [True]
        assert not events and capture in wasapi._OWNERS
        with pytest.raises(ASRError, match="仍在释放"):
            WasapiRecording("system", None, None, None).start()
    finally:
        devices.release.set()
        capture.thread.join(3)
    assert events == [3200, "finish", "close", "finish"]
    assert capture not in wasapi._OWNERS


@pytest.mark.parametrize("failure", ["close", "terminate", "finish"])
def test_cleanup_failure_releases_device_and_completes_waiters(devices, failure):
    finished = []

    def fail():
        raise RuntimeError(failure)

    archive = SimpleNamespace(finish=fail if failure == "finish" else lambda: finished.append(True))
    capture = WasapiRecording("system", None, None, None, archive=archive)
    capture.start()
    if failure == "close":
        devices.latest("system").close = fail
    if failure == "terminate":
        devices.terminate = fail
    with pytest.raises(ASRError, match=failure):
        capture.stop()
    capture.thread.join(3)
    assert capture.ready_event.is_set() and capture.done_event.is_set()
    assert capture not in wasapi._OWNERS and (finished or failure == "finish")
    fresh = WasapiRecording("system", None, None, None)
    fresh.request_stop()
    fresh.start()
    fresh.stop()
