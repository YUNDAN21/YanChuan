"""Transient on-disk PCM for audio that recognition has not reached yet."""

import logging
import os
import tempfile
import threading

import numpy as np

from livecaptions_asr.domain import ASRError

logger = logging.getLogger(__name__)
RATE = 16000


class PcmSpool:
    """AudioSink that keeps the whole capture timeline so slow recognition loses nothing.

    It is not a saved recording: the file is created on first write in the system temporary
    directory, opened delete-on-close, and removed by ``close()`` or when the process ends.
    A disk failure disables the spool instead of failing capture; the capture's in-memory
    buffer then applies as if there were no spool.
    """

    def __init__(self, directory: str | os.PathLike | None = None):
        self._directory = directory
        self._file = None
        self._frames = 0
        self._closed = False
        self._lock = threading.Lock()

    @property
    def duration(self) -> float:
        return self._frames / RATE

    def append(self, samples: np.ndarray) -> None:
        pcm = (np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes()
        with self._lock:
            if self._closed:
                return
            try:
                if self._file is None:
                    self._file = tempfile.TemporaryFile(  # noqa: SIM115 - open until close()
                        prefix="yanchuan-backlog-", suffix=".pcm", dir=self._directory
                    )
                self._file.seek(0, os.SEEK_END)
                self._file.write(pcm)
            except OSError:
                logger.exception("Backlog spool write failed; falling back to the memory buffer")
                self._close_locked()
                return
            self._frames += len(pcm) // 2

    def samples(self, start: float, end: float) -> np.ndarray:
        begin, finish = round(start * RATE), round(end * RATE)
        with self._lock:
            if self._file is None or begin < 0 or finish > self._frames:
                raise ASRError("capture_backlog", "临时音频中没有这段录音。")
            try:
                self._file.seek(begin * 2)
                data = self._file.read((finish - begin) * 2)
            except OSError as exc:
                logger.exception("Backlog spool read failed; falling back to the memory buffer")
                self._close_locked()
                raise ASRError("capture_backlog", "临时音频读取失败。") from exc
        return np.frombuffer(data, dtype="<i2").astype(np.float32) / 32768

    def finish(self) -> None:
        """Writing has ended; the audio stays readable until close()."""
        with self._lock:
            if self._file is not None and not self._closed:
                try:
                    self._file.flush()
                except OSError:
                    logger.exception("Backlog spool flush failed")
                    self._close_locked()

    def close(self) -> None:
        with self._lock:
            self._close_locked()

    def _close_locked(self):
        self._closed = True
        self._frames = 0
        if self._file is not None:
            try:
                self._file.close()
            except OSError:
                logger.exception("Backlog spool close failed")
            self._file = None
