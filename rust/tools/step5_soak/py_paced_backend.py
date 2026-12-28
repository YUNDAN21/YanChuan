"""Production JSONL transport with a tool-owned paced PCM capture factory."""

import argparse
import ctypes
import io
import logging
import math
import os
import queue
import sys
import threading
import wave
from pathlib import Path
from time import monotonic

if __name__ == "__main__" and sys.platform == "win32":
    ctypes.windll.kernel32.SetErrorMode(0x8003)

import numpy as np
from livecaptions_backend.__main__ import serve

from livecaptions_asr import AudioData

RATE = 16000
BLOCK = RATE


class PacedFileCapture:
    """A bounded, seekable view of a repeated PCM16 master, paced by monotonic time."""

    def __init__(self, path, *, speed=None, loops=1, recording=None, clock=monotonic):
        if loops < 1 or (speed is not None and (not math.isfinite(speed) or speed <= 0)):
            raise ValueError("Invalid replay speed or loop count")
        self.path = path
        with wave.open(str(path), "rb") as stream:
            if (stream.getframerate(), stream.getnchannels(), stream.getsampwidth()) != (
                RATE,
                1,
                2,
            ):
                raise ValueError("Expected 16 kHz mono PCM16 WAV")
            self.frames = stream.getnframes()
        if self.frames < RATE // 10:
            raise ValueError("WAV must contain at least 0.1 seconds")
        self.total = self.frames * loops
        if self.total > 2**53:
            raise ValueError("Too many replay frames")
        if self.total * 2 > 0xFFFFFFFF - 36 and recording is not None:
            raise ValueError("Recording exceeds WAV length limit")
        self.speed = speed
        self.recording = recording
        self.clock = clock
        self.timing_lock = threading.RLock()
        self.io_lock = threading.Lock()
        self.stream = None
        self.started = None
        self.duration = 0.0
        self.stopped = False
        self.written = 0

    def start(self):
        with self.timing_lock:
            if self.started is not None or self.stopped:
                return
            self.stream = wave.open(str(self.path), "rb")  # noqa: SIM115 - owned until close
            self.started = self.clock()

    def _read(self, start, count):
        while count:
            offset = start % self.frames
            size = min(count, self.frames - offset, BLOCK)
            self.stream.setpos(offset)
            data = self.stream.readframes(size)
            if len(data) != size * 2:
                raise OSError("Truncated WAV")
            yield data
            start += size
            count -= size

    def status(self):
        with self.timing_lock:
            if self.started is not None and not self.stopped:
                elapsed = max(0, self.clock() - self.started)
                total = self.total / RATE
                self.duration = total if self.speed is None else min(total, elapsed * self.speed)
                self.stopped = self.duration >= total
            return {
                "state": "stopped" if self.stopped or self.started is None else "recording",
                "duration_seconds": self.duration,
            }

    def heartbeat(self):
        target = min(self.total, round(self.status()["duration_seconds"] * RATE))
        if self.recording is None:
            return
        with self.io_lock:
            for data in self._read(self.written, max(0, target - self.written)):
                self.recording.append_pcm(data)
                self.written += len(data) // 2

    def window(self, start, end):
        if not (math.isfinite(start) and math.isfinite(end) and 0 <= start <= end):
            raise ValueError("Invalid replay window")
        available = round(self.status()["duration_seconds"] * RATE)
        first, last = min(round(start * RATE), available), min(round(end * RATE), available)
        if last - first > RATE * 16:
            raise ValueError("Replay window exceeds 16 seconds")
        with self.io_lock:
            data = b"".join(self._read(first, last - first))
        return AudioData.from_pcm16k(np.frombuffer(data, dtype="<i2").astype(np.float32) / 32768)

    def request_stop(self):
        with self.timing_lock:
            self.status()
            self.stopped = True

    def stop(self):
        self.request_stop()
        self.heartbeat()
        if self.recording is not None:
            self.recording.finish()

    def close(self):
        self.stop()
        with self.io_lock:
            if self.stream is not None:
                self.stream.close()
                self.stream = None


def service_from_pcm(root, path, *, observer, runtime=None, speed=None, loops=1, **options):
    from livecaptions_service import DesktopRuntime, DesktopService

    runtime = runtime if runtime is not None else DesktopRuntime(root)
    original_runner = runtime.runner

    def runner(selection, *, recording=None):
        result = original_runner(selection, recording=recording)
        result.capture_factory = lambda: PacedFileCapture(
            path, speed=speed, loops=loops, recording=recording
        )
        return result

    runtime.runner = runner
    return DesktopService(root, runtime=runtime, observer=observer, **options)


class RepeatService:
    """Limit explicit meeting starts in the verification transport."""

    def __init__(self, factory, observer, repeat):
        self.finished = queue.SimpleQueue()
        self.remaining = repeat
        self.pending = None

        def publish(event):
            if event.name == "finished":
                self.finished.put(event.session_id)
            observer(event)

        self.service = factory(publish)

    def __getattr__(self, name):
        return getattr(self.service, name)

    def start(self, mode="meeting", **params):
        if mode != "meeting":
            return self.service.start(mode, **params)
        # The transport serializes starts. A session can finish before start returns.
        while True:
            try:
                session = self.finished.get_nowait()
            except queue.Empty:
                break
            if session == self.pending:
                self.pending = None
        if self.pending is not None:
            raise RuntimeError("请等待当前回放会议结束")
        if self.remaining == 0:
            raise RuntimeError("已达到验证会议场数")
        result = self.service.start(mode, **params)
        self.pending = result["session_id"]
        self.remaining -= 1
        return result


def main():
    if sys.platform == "win32":
        import multiprocessing

        pythonw = Path(sys.executable).with_name("pythonw.exe")
        if pythonw.exists():
            multiprocessing.set_executable(str(pythonw))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--native-library", type=Path)
    parser.add_argument("--device")
    parser.add_argument("--verify-pcm", required=True, type=Path)
    parser.add_argument("--verify-speed", type=float)
    parser.add_argument("--verify-loops", type=int, default=1)
    parser.add_argument(
        "--verify-repeat",
        type=int,
        help="Maximum number of explicitly started replay meetings",
    )
    args = parser.parse_args()
    if args.verify_repeat is not None and args.verify_repeat < 1:
        parser.error("repeat must be positive")
    # Validate the WAV and replay options before accepting requests.
    PacedFileCapture(args.verify_pcm, speed=args.verify_speed, loops=args.verify_loops)
    wire = io.TextIOWrapper(
        os.fdopen(os.dup(sys.stdout.fileno()), "wb"),
        encoding="utf-8",
        newline="\n",
        write_through=True,
    )
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    sys.stdout = sys.stderr
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    logging.basicConfig(
        level=logging.INFO,
        stream=sys.stderr,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )

    def factory(root, *, observer):
        from livecaptions_service import DesktopRuntime

        runtime = DesktopRuntime(root, library_path=args.native_library, device=args.device)

        def create(observe):
            return service_from_pcm(
                root,
                args.verify_pcm,
                observer=observe,
                runtime=runtime,
                speed=args.verify_speed,
                loops=args.verify_loops,
            )

        if args.verify_repeat is not None:
            return RepeatService(create, observer, args.verify_repeat)
        return create(observer)

    try:
        serve(sys.stdin, wire, args.root.resolve(), service_factory=factory)
    finally:
        wire.close()


if __name__ == "__main__":
    main()
