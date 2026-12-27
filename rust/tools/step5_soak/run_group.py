"""Run a serial group of meetings through one isolated backend process."""

import argparse
import contextlib
import json
import math
import os
import queue
import shutil
import sqlite3
import subprocess
import sys
import threading
import uuid
import wave
from contextlib import closing
from pathlib import Path
from time import monotonic

HERE = Path(__file__).resolve().parent


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def write_line(stream, value):
    stream.write(json.dumps(value, ensure_ascii=False) + "\n")
    stream.flush()


class Backend:
    def __init__(self, command, directory):
        self.origin = monotonic()
        self.directory = directory
        self.messages = queue.Queue()
        self.process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.wire = (directory / "wire.jsonl").open("wb")
        self.requests = (directory / "requests.jsonl").open("w", encoding="utf-8")
        self.request_id = 0
        self.threads = [
            threading.Thread(target=self.read_wire),
            threading.Thread(target=self.read_stderr),
        ]
        for thread in self.threads:
            thread.start()

    def now(self):
        return monotonic() - self.origin

    def read_wire(self):
        try:
            with (self.directory / "wire-timed.jsonl").open("w", encoding="utf-8") as timed:
                for line in self.process.stdout:
                    stamp = self.now()
                    self.wire.write(line)
                    self.wire.flush()
                    message = json.loads(line)
                    write_line(timed, {"seconds": stamp, "message": message})
                    self.messages.put((stamp, message))
        finally:
            self.messages.put((self.now(), None))

    def read_stderr(self):
        with (
            (self.directory / "stderr.log").open("wb") as raw,
            (self.directory / "stderr-timed.jsonl").open("w", encoding="utf-8") as timed,
        ):
            for line in self.process.stderr:
                raw.write(line)
                raw.flush()
                write_line(
                    timed,
                    {
                        "seconds": self.now(),
                        "line": line.decode("utf-8", errors="replace").rstrip("\r\n"),
                    },
                )

    def send(self, method, params=None):
        self.request_id += 1
        message = {"id": self.request_id, "method": method, "params": params or {}}
        write_line(self.requests, {"seconds": self.now(), "message": message})
        self.process.stdin.write((json.dumps(message, ensure_ascii=False) + "\n").encode("utf-8"))
        self.process.stdin.flush()
        return self.request_id

    def receive(self, deadline):
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise TimeoutError("Backend response timed out")
        stamp, message = self.messages.get(timeout=remaining)
        if message is None:
            raise RuntimeError("Backend stdout closed")
        return stamp, message

    def request(self, method, params=None):
        request_id = self.send(method, params)
        deadline = monotonic() + 60
        while True:
            _, message = self.receive(deadline)
            if message.get("id") == request_id:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message["result"]

    def close(self):
        try:
            if self.process.poll() is None:
                self.process.stdin.close()
                try:
                    self.process.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait()
        finally:
            for thread in self.threads:
                thread.join()
            self.wire.close()
            self.requests.close()
            self.process.stdout.close()
            self.process.stderr.close()
            with contextlib.suppress(OSError):
                self.process.stdin.close()


class Sampler:
    def __init__(self, backend, expected):
        self.backend = backend
        self.expected = expected
        self.recording = None
        self.stop = threading.Event()
        self.wake = threading.Event()
        self.process = subprocess.Popen(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-File", str(HERE / "sampler.ps1")],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            errors="replace",
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.thread = threading.Thread(target=self.run)
        self.thread.start()

    def phase(self, recording=None):
        self.recording = recording
        self.wake.set()

    def run(self):
        with (self.backend.directory / "samples.jsonl").open("w", encoding="utf-8") as stream:
            while not self.stop.is_set():
                started = self.backend.now()
                self.wake.clear()
                try:
                    self.process.stdin.write(f"{self.backend.process.pid}\n")
                    self.process.stdin.flush()
                    row = json.loads(self.process.stdout.readline())
                except (OSError, ValueError) as exc:
                    write_line(stream, {"seconds": started, "error": str(exc)})
                    return
                write_line(stream, {"seconds": started, **row})
                recording = self.recording
                interval = (
                    1
                    if recording is None
                    or started - recording < 60
                    or (started - recording >= self.expected - 30)
                    else 5
                )
                self.wake.wait(max(0, interval - (self.backend.now() - started)))

    def close(self):
        self.stop.set()
        self.wake.set()
        self.thread.join(timeout=10)
        if self.thread.is_alive():
            self.process.kill()
            self.thread.join()
        with contextlib.suppress(OSError):
            self.process.stdin.close()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdout.close()


def run_meetings(backend, sampler, duration, speed, repeat, root):
    """Finish and save each meeting before requesting the next in the same process."""
    meetings = []
    for index in range(1, repeat + 1):
        run = run_meeting(backend, sampler, duration, speed)
        snapshot = backend.request("snapshot")
        if (
            snapshot["session_id"] != run["session_id"]
            or snapshot["active"]
            or snapshot["state"] != "ended"
            or snapshot["meeting"]["directory"] != run["meeting_directory"]
            or snapshot["meeting"]["entries"] != run["entries"]
        ):
            raise RuntimeError("Finished meeting differs from the backend snapshot")
        export = backend.request("meetings.export")
        if not export["success"]:
            raise RuntimeError(f"Transcript export failed: {export['error']}")
        save_meeting(backend.directory, run, root, index)
        meetings.append(run)
    return meetings


def run_meeting(backend, sampler, duration, speed):
    started = backend.now()
    sampler.phase()
    request_id = backend.send(
        "session.start",
        {"mode": "meeting", "title": "Soak", "selection": {"language": "auto"}},
    )
    deadline = monotonic() + max(180, duration / speed * 3 + 120)
    run = None
    session_id = None
    while session_id is None or run is None or "end_seconds" not in run:
        stamp, message = backend.receive(deadline)
        if message.get("id") == request_id:
            if "error" in message:
                raise RuntimeError(f"session.start: {message['error']}")
            session_id = message["result"]["session_id"]
        if message.get("type") != "event":
            continue
        session = message["session_id"]
        name, payload = message["name"], message["payload"]
        if name == "meeting.loaded":
            if run is not None:
                raise RuntimeError("Duplicate meeting for session")
            run = {
                "session_id": session,
                "start_seconds": started,
                "duration_seconds": duration,
                "meeting_directory": payload["directory"],
                "entries": [],
                "startup_progress": [],
                "errors": [],
                "export_error": "",
            }
        if run is None or session != run["session_id"]:
            continue
        if name == "state":
            run["state"] = payload["state"]
            if run["state"] == "recording":
                run["recording_seconds"] = stamp
                sampler.phase(stamp)
            elif run["state"] in {"draining", "ended", "error"}:
                sampler.phase()
        elif name == "progress":
            run["startup_progress"].append({"received_seconds": stamp, **payload})
            if payload["stage"] == "audio_start" and payload["state"] == "completed":
                run["capture_start_seconds"] = stamp
        elif name == "transcript":
            run["entries"].append(payload)
        elif name == "error":
            run["errors"].append(payload)
        elif name == "summary.export":
            run["export_error"] = payload
        elif name == "finished":
            run["end_seconds"] = stamp
            if run.get("state") != "ended" or "recording_seconds" not in run:
                raise RuntimeError(f"Meeting did not complete normally: {run.get('state')}")
    if run["session_id"] != session_id:
        raise RuntimeError("Unexpected verification meeting sequence")
    return run


def save_meeting(output, run, root, index):
    directory = output / f"meeting-{index:02d}"
    meeting = Path(run["meeting_directory"]).resolve()
    if meeting.parent != (root / "data/meetings").resolve():
        raise RuntimeError("Meeting directory outside isolated data root")
    with closing(
        sqlite3.connect((meeting / "meeting.sqlite3").as_uri() + "?mode=ro", uri=True)
    ) as db:
        db.row_factory = sqlite3.Row
        entries = [dict(row) for row in db.execute("SELECT * FROM transcript ORDER BY id")]
    if entries != run["entries"]:
        raise RuntimeError("Wire transcript differs from committed transcript")
    if run["export_error"]:
        raise RuntimeError(f"Transcript export failed: {run['export_error']}")
    directory.mkdir()
    shutil.copyfile(meeting / "transcript.md", directory / "transcript.md")
    write_json(directory / "transcript.json", entries)
    recording = meeting / "recording.wav"
    run["recording_path"] = str(recording) if recording.is_file() else None
    if run["recording_path"]:
        with wave.open(str(recording), "rb") as source:
            run["recording_frames"] = source.getnframes()
    run["index"] = index
    del run["entries"]
    write_json(directory / "run.json", run)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--variant", choices=["rust", "python"], required=True)
    parser.add_argument("--backend", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--audio", type=Path, required=True)
    parser.add_argument("--model-store", type=Path, required=True)
    parser.add_argument("--native-library", type=Path, required=True)
    parser.add_argument("--ort-library", type=Path, required=True)
    parser.add_argument("--device", default="Vulkan1")
    parser.add_argument("--speed", type=float, default=12)
    parser.add_argument("--loops", type=int, default=10)
    parser.add_argument("--repeat", type=int, default=1)
    args = parser.parse_args()
    if min(args.loops, args.repeat) < 1 or not math.isfinite(args.speed) or args.speed <= 0:
        parser.error("positive speed, loops and repeat required")
    if args.variant == "rust" and args.backend is None:
        parser.error("Rust executable required")
    with wave.open(str(args.audio), "rb") as source:
        duration = source.getnframes() / source.getframerate() * args.loops
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    root = output / "root"
    settings = root / "data"
    settings.mkdir(parents=True)
    write_json(
        settings / "model-settings.json",
        {
            "selected_model": "qwen-0.6b",
            "source": "huggingface",
            "directory": str(args.model_store.resolve()),
            "model_file": None,
            "device": args.device,
        },
    )
    write_json(
        settings / "meeting-settings.json",
        {"automatic_summary": False, "recording_retention": "all"},
    )
    write_json(settings / "caption-settings.json", {"enabled": False})
    command = (
        [str(args.backend.resolve()), "--ort-library", str(args.ort_library.resolve())]
        if args.variant == "rust"
        else [sys.executable, str(HERE / "py_paced_backend.py")]
    )
    command += [
        "--root",
        str(root),
        "--native-library",
        str(args.native_library.resolve()),
        "--device",
        args.device,
        "--verify-pcm",
        str(args.audio.resolve()),
        "--verify-speed",
        str(args.speed),
        "--verify-loops",
        str(args.loops),
        "--verify-repeat",
        str(args.repeat),
    ]
    write_json(
        output / "group.json",
        {
            "variant": args.variant,
            "repeat": args.repeat,
            "loops": args.loops,
            "speed": args.speed,
            "device": args.device,
            "command": command,
        },
    )
    os.environ["PYTHONUTF8"] = "1"
    # A distinct TMP keeps spool artifacts attributable to this process group.
    temp = output / ("temp-" + uuid.uuid4().hex)
    temp.mkdir()
    os.environ["TEMP"] = os.environ["TMP"] = str(temp)
    backend = Backend(command, output)
    sampler = None
    completed_normally = False
    try:
        sampler = Sampler(backend, duration / args.speed)
        backend.request("hello")
        run_meetings(backend, sampler, duration, args.speed, args.repeat, root)
        backend.request("shutdown")
        if backend.process.wait(timeout=60) != 0:
            raise RuntimeError("Backend exited with an error")
        completed_normally = True
    finally:
        if sampler is not None:
            sampler.close()
        backend.close()
        write_json(
            output / "cleanup.json",
            {
                "backlog_files": [p.name for p in temp.glob("*.pcm")],
                "completed_normally": completed_normally,
                "exit_code": backend.process.returncode,
            },
        )


if __name__ == "__main__":
    main()
