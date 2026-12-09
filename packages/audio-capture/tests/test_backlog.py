"""Falling behind the capture buffer skips lost audio instead of ending the meeting."""

import threading
from types import SimpleNamespace

import numpy as np
import pytest
from livecaptions_audio.session import SessionRunner

from livecaptions_asr.domain import ASRError, AudioData


class BufferedCapture:
    """Holds only the newest ``buffer`` seconds, like the WASAPI ring buffer."""

    def __init__(self, duration=200.0, buffer=90.0, fail=None):
        self.duration, self.buffer, self.fail = duration, buffer, fail
        self.stopped = False
        self.closes = 0

    def start(self):
        pass

    def heartbeat(self):
        pass

    def request_stop(self):
        self.stopped = True

    def stop(self):
        self.stopped = True

    def close(self):
        self.closes += 1

    def status(self):
        state = "stopped" if self.stopped else "recording"
        return {"state": state, "duration_seconds": self.duration, "buffer_seconds": self.buffer}

    def window(self, start, end):
        if self.fail is not None:
            raise self.fail
        if start < self.duration - self.buffer + 0.1:
            raise ASRError("capture_backlog", "识别落后超出音频缓冲")
        return AudioData.from_pcm16k(np.full(round((end - start) * 16000), 0.1, np.float32))


class CountingStream:
    closed = False

    def __init__(self):
        self.samples = 0
        self.silence = 0

    def feed(self, samples, *, emit_partial):
        self.samples += len(samples)
        if not np.any(samples):
            self.silence += len(samples)
        return []

    def finish(self):
        self.closed = True
        return []

    def cancel(self):
        self.closed = True


def test_backlog_skips_lost_audio_and_keeps_the_timeline(caplog):
    caplog.set_level("INFO", logger="livecaptions_audio.session")
    capture = BufferedCapture()
    stream_box = {}
    stop = threading.Event()
    runner = SessionRunner(
        SimpleNamespace(
            prepare=lambda: None,
            create_stream=lambda **kw: stream_box.setdefault("stream", CountingStream()),
        ),
        lambda: None,
        lambda: capture,
    )
    warnings = []
    capture.start = lambda: stop.set()  # stop right after the device opens: drain the buffer
    runner.run(
        "auto", stop, threading.Event(), lambda _: None, lambda _: None, on_warning=warnings.append
    )
    stream = stream_box["stream"]
    # Everything up to 115.1 s (buffer start plus margin) is lost and fed as silence.
    assert stream.silence == round(115.1 * 16000)
    assert stream.samples == 200 * 16000
    assert len(warnings) == 1 and "115" in warnings[0]
    assert stream.closed
    assert capture.closes == 1
    # The backend log records the loss and the session totals, not only the UI notice.
    assert "fell behind the capture buffer at=0.0s skipped=115.1s" in caplog.text
    assert "capture ended audio=200.0s recognized=200.0s lag=0.0s skipped=115.1s" in caplog.text


def test_other_capture_errors_still_end_the_session():
    capture = BufferedCapture(fail=ASRError("capture_failed", "设备错误"))
    stop = threading.Event()
    runner = SessionRunner(
        SimpleNamespace(prepare=lambda: None, create_stream=lambda **kw: CountingStream()),
        lambda: None,
        lambda: capture,
    )
    capture.start = lambda: stop.set()
    with pytest.raises(ASRError, match="设备错误"):
        runner.run("auto", stop, threading.Event(), lambda _: None, lambda _: None)
    assert capture.closes == 1


def test_backlog_read_from_disk_is_announced_once_and_loses_nothing(caplog):
    caplog.set_level("INFO", logger="livecaptions_audio.session")

    class SpooledCapture(BufferedCapture):
        def window(self, start, end):
            return AudioData.from_pcm16k(np.full(round((end - start) * 16000), 0.1, np.float32))

    capture = SpooledCapture()
    stream_box = {}
    stop = threading.Event()
    runner = SessionRunner(
        SimpleNamespace(
            prepare=lambda: None,
            create_stream=lambda **kw: stream_box.setdefault("stream", CountingStream()),
        ),
        lambda: None,
        lambda: capture,
    )
    warnings = []
    capture.start = lambda: stop.set()
    runner.run(
        "auto", stop, threading.Event(), lambda _: None, lambda _: None, on_warning=warnings.append
    )
    stream = stream_box["stream"]
    assert stream.silence == 0 and stream.samples == 200 * 16000
    assert len(warnings) == 1 and "暂存" in warnings[0]
    assert "reading the disk backlog" in caplog.text
    assert "skipped=0.0s" in caplog.text
