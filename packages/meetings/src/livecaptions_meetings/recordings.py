"""Meeting-owned recording files, bounded streaming writes and retention plans."""

import os
import sqlite3
import struct
import threading
from contextlib import ExitStack, closing
from dataclasses import dataclass
from pathlib import Path

from .deletion import _reject_link
from .ownership import acquire

RECORDING_FILENAME = "recording.wav"
RATE = 16000


def _header(size):
    if size > 0xFFFFFFFF - 36:
        raise OSError("录音超过 WAV 文件的 4 GiB 上限")
    return (
        b"RIFF"
        + struct.pack("<I", size + 36)
        + b"WAVEfmt "
        + struct.pack("<IHHIIHH", 16, 1, 1, RATE, RATE * 2, 2, 16)
        + b"data"
        + struct.pack("<I", size)
    )


def recording_path(directory):
    path = Path(directory) / RECORDING_FILENAME
    _reject_link(path)
    return path if path.is_file() else None


def repair_recording(directory):
    """Recover a task-owned PCM WAV from its physical length after abrupt termination."""
    path = recording_path(directory)
    if path is None:
        return
    owner = acquire(path.parent / ".lc-recording.lock")
    if owner:
        with owner:
            _repair(path)


def _repair(path):
    with path.open("rb", buffering=0) as stream:
        header = stream.read(44)
        if (
            len(header) != 44
            or header[:4] != b"RIFF"
            or header[8:36] != _header(0)[8:36]
            or header[36:40] != b"data"
        ):
            raise ValueError("录音 WAV 文件头无效")
        physical_size = path.stat().st_size
        size = max(0, physical_size - 44) // 2 * 2
        repaired_header = _header(size)
        if header == repaired_header and physical_size == 44 + size:
            return
    with path.open("r+b", buffering=0) as stream:
        stream.write(repaired_header)
        stream.truncate(44 + size)


class MeetingRecording:
    """Write PCM16 incrementally; failures preserve the partial file and report only once."""

    def __init__(self, directory, on_error, *, on_available=None):
        self.path = Path(directory) / RECORDING_FILENAME
        self.on_error = on_error
        self.on_available = on_available
        self._file = None
        self._owner = None
        self._closed = False
        self._failed = False
        self._lock = threading.Lock()
        self.frames = 0
        self._announced = False

    def _failure(self):
        self._failed = True
        if self._file is not None:
            try:
                self._file.close()
            except OSError:
                pass
            self._file = None
        self._release()
        self.on_error("原始录音写入失败，转写继续；已写出的部分保留，请检查磁盘空间和目录权限。")

    def _release(self):
        if self._owner:
            self._owner.close()
            self._owner = None

    def append_pcm(self, pcm):
        with self._lock:
            if self._closed or self._failed:
                return
            try:
                if self._file is None:
                    self._owner = acquire(self.path.parent / ".lc-recording.lock")
                    if not self._owner:
                        raise OSError("录音正在使用")
                    self._file = self.path.open("xb", buffering=0)
                    self._file.write(_header(0))
                _header(self.frames * 2 + len(pcm))
                self._file.seek(0, os.SEEK_END)
                if self._file.write(pcm) != len(pcm):
                    raise OSError("录音写入不完整")
                self.frames += len(pcm) // 2
                self._file.seek(0)
                self._file.write(_header(self.frames * 2))
                if not self._announced:
                    self._announced = True
                    if self.on_available is not None:
                        self.on_available()
            except (OSError, ValueError):
                self._failure()

    def finish(self):
        with self._lock:
            if self._closed:
                return
            self._closed = True
            if self._file is not None:
                try:
                    self._file.close()
                    self._file = None
                except OSError:
                    if not self._failed:
                        self._failure()
            self._release()


def validate_retention(mode, count):
    if mode not in {"none", "recent", "all"}:
        raise ValueError("不支持的录音保留方式")
    if isinstance(count, bool) or not isinstance(count, int) or not 1 <= count <= 999:
        raise ValueError("录音保留数量须为 1–999 的整数")


@dataclass(frozen=True)
class RecordingFile:
    path: Path
    started_at: str
    bytes: int


def recording_files(root):
    root = Path(root).resolve()
    if not root.exists():
        return []
    files = []
    for directory in root.iterdir():
        _reject_link(directory)
        if not directory.is_dir():
            continue
        path = recording_path(directory)
        database = directory / "meeting.sqlite3"
        if path is None or not database.is_file():
            continue
        _reject_link(database)
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            row = db.execute("SELECT started_at FROM meeting").fetchone()
        if row:
            files.append(RecordingFile(path, row[0], path.stat().st_size))
    return sorted(files, key=lambda item: (item.started_at, str(item.path)), reverse=True)


def plan_recording_retention(root, mode, count=10, *, active_directories=()):
    """Return only recordings to remove, ordered by meeting start; active files count but stay."""
    validate_retention(mode, count)
    files = recording_files(root)
    if mode == "all":
        return []
    active = {Path(item).resolve() for item in active_directories}
    older = files[count:] if mode == "recent" else files
    result = []
    for item in older:
        if item.path.parent.resolve() not in active:
            owner = acquire(item.path.parent / ".lc-recording.lock")
            if owner:
                owner.close()
                result.append(item)
    return result


def apply_recording_retention(root, mode, count=10, *, active_directories=(), confirmed_plan=None):
    """Apply the policy, or only the exact files a settings editor has already confirmed."""
    validate_retention(mode, count)
    plan = (
        plan_recording_retention(root, mode, count, active_directories=active_directories)
        if confirmed_plan is None
        else list(confirmed_plan)
    )
    root = Path(root).resolve()
    active = {Path(item).resolve() for item in active_directories}
    for item in plan:
        _reject_link(item.path.parent)
        _reject_link(item.path)
        if item.path.name != RECORDING_FILENAME or item.path.parent.resolve().parent != root:
            raise ValueError("只能清理会议目录内的固定录音文件")
        if item.path.parent.resolve() in active:
            raise ValueError("正在录音的会议不能清理")
    with ExitStack() as owners:
        for item in plan:
            owner = acquire(item.path.parent / ".lc-recording.lock")
            if owner is None:
                raise ValueError("正在录音的会议不能清理")
            owners.enter_context(owner)
            if item.path.stat().st_size != item.bytes:
                raise ValueError("录音已变化，请重新确认")
        for item in plan:
            item.path.unlink()
    return plan
