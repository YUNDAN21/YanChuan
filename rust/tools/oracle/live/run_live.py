"""Generate the Python side of the M6 capture replays using synthetic audio."""

import json
import platform
import sys
import tempfile
import threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import numpy as np
from livecaptions_audio import PcmSpool, WasapiRecording, wasapi
from livecaptions_audio.recording import RecordingBacklog
from livecaptions_audio.session import SessionRunner
from oracle_common import ORACLE, RATE, as_json, write_array

from livecaptions_asr.domain import ASRError, AudioData
from livecaptions_asr.results import Segment, StreamEvent


def record(rows, kind, **fields):
    rows.append({"kind": kind, **fields})


def save(directory, name, mode, rows, chunks):
    pcm = np.concatenate(chunks).astype("<f4", copy=False)
    meta = {
        "kind": "meta",
        "case": name,
        "mode": mode,
        "language": "auto",
        "input": "live/cases.json",
        "device": "scripted",
        "threads": 1,
        "sample_rate": RATE,
        "input_samples": len(pcm),
        "appended_silence_samples": 0,
        "packet_samples": None,
        "python_version": platform.python_version(),
        "numpy_version": np.__version__,
        "onnxruntime_version": None,
        "crispasr_version": None,
    }
    target = directory / name
    target.with_suffix(".jsonl").write_text(
        "".join(as_json(row) + "\n" for row in [meta, *rows, {"kind": "end", "ok": True}]),
        encoding="utf-8",
    )
    write_array(target.with_suffix(".f32"), pcm, "f32")


class SessionCapture:
    def __init__(self, case, rows, stop, cancel, spool):
        self.case = case
        self.rows = rows
        self.stop_signal = stop
        self.cancel_signal = cancel
        self.spool = spool
        self.poll = 0
        self.stopped = False

    def start(self):
        record(self.rows, "lifecycle", action="capture.start")
        if self.case.get("window") == "spool":
            self.spool.append(np.full(round(self.case["polls"][-1] * RATE), 0.1, np.float32))

    def heartbeat(self):
        self.poll += 1
        assert self.poll <= len(self.case["polls"]), f"{self.case['name']}: polls exhausted"
        if self.poll == self.case.get("stop_at"):
            self.stop_signal.set()
        if self.poll == self.case.get("cancel_at"):
            self.cancel_signal.set()

    def status(self):
        stopped = self.stopped or self.poll >= self.case.get("stopped_at", sys.maxsize)
        return {
            "state": "stopped" if stopped else "recording",
            "duration_seconds": float(self.case["polls"][self.poll - 1]),
            "buffer_seconds": self.case.get("buffer"),
        }

    def window(self, start, end):
        status = self.status()
        buffer = status["buffer_seconds"]
        path = "memory"
        if buffer is not None and start < status["duration_seconds"] - buffer + 0.1:
            path = self.case["window"]
        record(self.rows, "read", start=start, end=end, path=path)
        if path == "backlog":
            raise ASRError("capture_backlog", "识别落后超出音频缓冲，这段音频已无法转写。")
        if path == "spool":
            return AudioData.from_pcm16k(self.spool.samples(start, end))
        return AudioData.from_pcm16k(np.full(round((end - start) * RATE), 0.1, np.float32))

    def stop(self):
        record(self.rows, "lifecycle", action="capture.stop")
        self.stopped = True

    def close(self):
        record(self.rows, "lifecycle", action="capture.close")
        self.spool.close()


class RangeStream:
    def __init__(self, rows, chunks):
        self.rows = rows
        self.chunks = chunks
        self.closed = False
        self.cursor = 0
        self.calls = 0

    def feed(self, samples, *, emit_partial):
        start, end = self.cursor, self.cursor + len(samples)
        self.chunks.append(samples.copy())
        self.cursor = end
        self.calls += 1
        record(
            self.rows,
            "feed",
            cursor=start / RATE,
            end=end / RATE,
            emit_partial=emit_partial,
            silent=not bool(np.any(samples)),
        )
        if not emit_partial:
            return []
        segment = Segment(
            self.calls, start / RATE, end / RATE, f"{start}:{end}", final=False, boundary="partial"
        )
        return [StreamEvent("partial", segment=segment)]

    def finish(self):
        self.closed = True
        record(self.rows, "lifecycle", action="stream.finish")
        segment = Segment(self.calls + 1, 0.0, self.cursor / RATE, f"0:{self.cursor}")
        return [StreamEvent("final", segment=segment)]

    def cancel(self):
        self.closed = True
        record(self.rows, "lifecycle", action="stream.cancel")


def run_session(case, directory):
    rows, chunks = [], []
    stop, cancel = threading.Event(), threading.Event()
    stream = RangeStream(rows, chunks)

    def events(batch):
        for event in batch:
            fields = event.segment.to_dict()
            del fields["inference_seconds"]
            record(rows, "event", event=event.kind, **fields)

    with tempfile.TemporaryDirectory() as tmp:
        capture = SessionCapture(case, rows, stop, cancel, PcmSpool(tmp))
        recognizer = SimpleNamespace(prepare=lambda: None, create_stream=lambda **_: stream)
        runner = SessionRunner(recognizer, lambda: object(), lambda: capture)
        runner.run(
            "auto",
            stop,
            cancel,
            events,
            lambda state: record(rows, "state", state=state),
            on_warning=lambda warning: record(rows, "warning", message=warning),
        )
    assert chunks and any(row["kind"] == "event" for row in rows)
    save(directory, case["name"], "M6a", rows, chunks)


def seeded_pcm(seed, count):
    values = np.empty(count, dtype="<f4")
    for index in range(count):
        seed = (seed * 1664525 + 1013904223) & 0xFFFFFFFF
        values[index] = (((seed >> 8) & 0xFFFF) - 32768) / 65536
    return values


class FakeInput:
    def __init__(self, callback, rate, channels):
        self.callback = callback
        self.rate = rate
        self.channels = channels

    def start_stream(self):
        pass

    def stop_stream(self):
        pass

    def close(self):
        pass

    def emit(self, step):
        assert (self.rate, self.channels) == (step["sample_rate"], step["channels"])
        pcm = seeded_pcm(step["seed"], step["frames"] * self.channels)
        _, result = self.callback(pcm.tobytes(), step["frames"], {}, step["flags"])
        assert result == 3


class FakePortAudio:
    def __init__(self, case):
        self.clock = float(case["origin"])
        self.devices = [
            {**device, "id": str(i), "name": device["kind"], "default": True}
            for i, device in enumerate(case["devices"])
        ]
        self.inputs = {}

    def open(self, **params):
        device = self.devices[params["input_device_index"]]
        assert params["frames_per_buffer"] == 1024 and not params["start"]
        assert params["rate"] == device["sample_rate"]
        assert params["channels"] == min(2, device["channels"])
        stream = FakeInput(params["stream_callback"], params["rate"], params["channels"])
        self.inputs[device["kind"]] = stream
        return stream

    def terminate(self):
        pass


class Writer:
    def __init__(self):
        self.pcm = bytearray()
        self.finishes = 0

    def append_pcm(self, pcm):
        self.pcm.extend(pcm)

    def finish(self):
        self.finishes += 1


def run_recording(case, directory):
    rows, chunks = [], []
    host = FakePortAudio(case)
    module = SimpleNamespace(PyAudio=lambda: host, paFloat32=1, paComplete=2, paContinue=3)
    writer = Writer()
    with (
        tempfile.TemporaryDirectory() as tmp,
        patch.object(wasapi, "_pyaudio", lambda: module),
        patch.object(wasapi, "_devices", lambda *_: host.devices),
        patch.object(wasapi, "perf_counter", lambda: host.clock),
    ):
        spool = PcmSpool(tmp)
        capture = WasapiRecording(
            case["source"],
            None,
            None,
            None,
            buffer_seconds=90.0,
            backlog=RecordingBacklog(spool, writer),
        )
        capture.start()
        try:
            host.clock = case["origin"] + case["first_status_time"]
            record(rows, "status", **capture.status())
            for step in case["steps"]:
                host.clock = case["origin"] + step["time"]
                if "track" in step:
                    host.inputs[step["track"]].emit(step)
                elif "source" in step:
                    source = capture.set_source(step["source"]).result(3)
                    record(rows, "source", source=source)
                elif step["stop"]:
                    capture.stop()
                record(rows, "status", **capture.status())
            for start, end in case["windows"]:
                pcm = capture.window(start, end).samples
                record(
                    rows, "recording_window", start=float(start), end=float(end), samples=len(pcm)
                )
                chunks.append(pcm)
            for warning in capture.warnings:
                record(rows, "warning", message=warning)
            assert writer.finishes == 1
            assert spool.duration == len(writer.pcm) / 2 / RATE
            with spool._lock:
                spool._file.seek(0)
                actual_spool = spool._file.read()
            assert actual_spool == writer.pcm
            for suffix, data in (("spool", actual_spool), ("recording", writer.pcm)):
                write_array(
                    directory / f"{case['name']}.{suffix}.i16",
                    np.frombuffer(data, dtype="<i2"),
                    "i16",
                )
        finally:
            if not capture.done_event.is_set():
                capture.stop()
            capture.close()
        assert not list(Path(tmp).iterdir())
        assert writer.finishes == 2
    save(directory, case["name"], "M6b", rows, chunks)


def main():
    cases = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
    directory = ORACLE / "live/python"
    directory.mkdir(parents=True, exist_ok=True)
    for case in cases["sessions"]:
        run_session(case, directory)
    run_recording(cases["recording"], directory)
    print(f"M6a {len(cases['sessions'])} cases, M6b 1 timeline → {directory}")


if __name__ == "__main__":
    main()
