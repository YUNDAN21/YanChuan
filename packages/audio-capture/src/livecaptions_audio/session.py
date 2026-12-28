"""Blocking session orchestration; no Qt, HTTP or concrete capture/model imports."""

import logging
import threading
from collections.abc import Callable
from concurrent.futures import Future
from time import monotonic
from typing import Protocol, runtime_checkable

import numpy as np

from livecaptions_asr.domain import ASRError, AudioData
from livecaptions_asr.results import StreamEvent
from livecaptions_asr.startup import StartupObserver, StartupTimer

logger = logging.getLogger(__name__)

# After falling behind the capture buffer, resume this far inside it so the next window
# does not immediately fall out again.
BACKLOG_MARGIN_SECONDS = 5.0
LAG_LOG_SECONDS = 60.0


class Capture(Protocol):
    def start(self): ...
    def status(self) -> dict: ...
    def heartbeat(self): ...
    def window(self, start: float, end: float) -> AudioData: ...
    def stop(self): ...


@runtime_checkable
class SwitchableCapture(Protocol):
    """Optional capture capability; switching does not reset the PCM timeline."""

    def set_source(self, source: str) -> Future[str]: ...


@runtime_checkable
class StoppableCapture(Protocol):
    """Nonblocking stop signal; stop() subsequently waits for capture teardown."""

    def request_stop(self): ...


@runtime_checkable
class ClosableCapture(Protocol):
    """Optional capture capability: release what stays readable after stop, e.g. a spool."""

    def close(self): ...


class SessionRunner:
    """One consumer per PCM stream; capture opens only after model preparation."""

    def __init__(
        self, recognizer, segmenter_factory: Callable, capture_factory: Callable[[], Capture]
    ):
        self.recognizer = recognizer
        self.segmenter_factory = segmenter_factory
        self.capture_factory = capture_factory
        self._capture: Capture | None = None
        self._capture_lock = threading.Lock()

    @staticmethod
    def _resume_point(error, status, cursor, available):
        """Where to continue after recognition fell out of the capture buffer, or re-raise."""
        buffer = status.get("buffer_seconds")
        if getattr(error, "code", None) != "capture_backlog" or buffer is None:
            raise error
        earliest = status["duration_seconds"] - buffer + 0.1
        return min(available, max(cursor, earliest + BACKLOG_MARGIN_SECONDS))

    def request_stop(self):
        """Signal the device independently of the recognition consumer."""
        with self._capture_lock:
            if isinstance(self._capture, StoppableCapture):
                self._capture.request_stop()

    def set_source(self, source: str) -> Future[str]:
        """Queue an input change without waiting for inference or reopening the stream."""
        with self._capture_lock:
            if self._capture is None:
                raise RuntimeError("当前没有正在采集的音频")
            if not isinstance(self._capture, SwitchableCapture):
                raise TypeError("当前采集器不支持切换音源")
            return self._capture.set_source(source)

    def run(
        self,
        language: str,
        stop: threading.Event,
        cancel: threading.Event,
        on_events: Callable[[list[StreamEvent]], None],
        on_state: Callable[[str], None],
        *,
        on_progress: StartupObserver | None = None,
        on_warning: Callable[[str], None] | None = None,
    ):
        timer = StartupTimer(on_progress)
        capture = stream = segmenter = None
        capture_stopped = False
        control_done = threading.Event()
        control = None
        cursor = duration = skipped_total = 0.0
        spooled = False
        try:
            on_state("preparing")
            with timer.phase("segmentation_prepare"):
                segmenter = self.segmenter_factory()
            if stop.is_set() or cancel.is_set():
                return
            if on_progress is None:
                self.recognizer.prepare()
            else:
                self.recognizer.prepare(on_progress=on_progress)
            if stop.is_set() or cancel.is_set():
                return
            with timer.phase("stream_setup"):
                stream = self.recognizer.create_stream(language=language, segmenter=segmenter)
                capture = self.capture_factory()
            if stop.is_set() or cancel.is_set():
                capture_stopped = True
                return
            with self._capture_lock:
                self._capture = capture

            def watch_stop():
                while not control_done.is_set():
                    if stop.is_set() or cancel.is_set():
                        self.request_stop()
                        return
                    control_done.wait(0.02)

            watcher = threading.Thread(target=watch_stop, name="capture-control", daemon=True)
            watcher.start()
            control = watcher
            with timer.phase("audio_start"):
                capture.start()
            if not stop.is_set() and not cancel.is_set():
                on_state("recording")
            cursor = 0.0
            lag_clock, lag_cursor = monotonic(), 0.0
            while True:
                capture.heartbeat()
                if cancel.is_set():
                    return
                if stop.is_set() and not capture_stopped:
                    with self._capture_lock:
                        self._capture = None
                    on_state("draining")
                    # A stop that times out is not retried during cleanup; the device stays
                    # owned by its capture until teardown really finishes.
                    capture_stopped = True
                    capture.stop()
                status = capture.status()
                frames = status.get("duration_frames")
                duration = frames / 16000 if frames is not None else status["duration_seconds"]
                if status["state"] == "error":
                    raise ASRError("capture_failed", "音频采集失败，请检查所选设备。")
                finished = status["state"] == "stopped"
                available = max(0, duration - (0 if finished else 0.15))
                if not finished:
                    available = int(available * 10) / 10
                if monotonic() - lag_clock >= LAG_LOG_SECONDS:
                    # Speed above 1.0 keeps up with live audio; a steady value below it means the
                    # backlog grows until it leaves the capture buffer.
                    logger.info(
                        "recognition lag=%.1fs speed=%.2fx",
                        status["duration_seconds"] - cursor,
                        (cursor - lag_cursor) / (monotonic() - lag_clock),
                    )
                    lag_clock, lag_cursor = monotonic(), cursor
                if available > cursor + 1e-5:
                    end = min(available, cursor + 1)
                    try:
                        audio = capture.window(cursor, end)
                    except ASRError as exc:
                        resume = self._resume_point(exc, status, cursor, available)
                        skipped = resume - cursor
                        logger.warning(
                            "recognition fell behind the capture buffer at=%.1fs skipped=%.1fs",
                            cursor,
                            skipped,
                        )
                        # The audio is gone; silence keeps every later timestamp aligned.
                        events = []
                        position = cursor
                        while position < resume - 1e-9:
                            step = min(1.0, resume - position)
                            silence = np.zeros(round(step * 16000), dtype=np.float32)
                            events.extend(stream.feed(silence, emit_partial=False))
                            position += step
                        if events:
                            on_events(events)
                        cursor = resume
                        skipped_total += skipped
                        if on_warning is not None:
                            on_warning(
                                f"识别速度跟不上实时录音，已跳过约 {max(1, round(skipped))} 秒"
                                "未转写的音频，录音继续。"
                            )
                        continue
                    buffer = status.get("buffer_seconds")
                    if not spooled and buffer is not None and cursor < duration - buffer:
                        # Read back from the capture's disk backlog: nothing is lost, but
                        # captions trail live audio and stopping takes longer to drain.
                        spooled = True
                        logger.warning(
                            "recognition fell behind the memory buffer at=%.1fs lag=%.1fs; "
                            "reading the disk backlog",
                            cursor,
                            duration - cursor,
                        )
                        if on_warning is not None:
                            on_warning(
                                "识别速度跟不上实时录音，字幕会延后显示。音频已暂存，"
                                "停止录音后会继续识别完剩余部分。"
                            )
                    events = list(stream.feed(audio.samples, emit_partial=available - cursor < 2))
                    if events:
                        on_events(events)
                    cursor = end
                    continue
                if finished:
                    if not cancel.is_set():
                        on_events(list(stream.finish()))
                    return
                stop.wait(0.05)
        finally:
            if capture is not None:
                logger.info(
                    "capture ended audio=%.1fs recognized=%.1fs lag=%.1fs skipped=%.1fs",
                    duration,
                    cursor,
                    duration - cursor,
                    skipped_total,
                )
            control_done.set()
            if control is not None:
                control.join()
            with self._capture_lock:
                self._capture = None
            # Cancellation and failures stop devices without additional inference.
            try:
                if capture is not None and control is not None and not capture_stopped:
                    capture.stop()
            finally:
                try:
                    if stream is not None and not stream.closed:
                        stream.cancel()
                    elif (
                        stream is None
                        and segmenter is not None
                        and (close := getattr(segmenter, "close", None))
                    ):
                        close()
                finally:
                    # Nothing reads the capture after this point.
                    if isinstance(capture, ClosableCapture):
                        capture.close()
