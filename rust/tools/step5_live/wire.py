"""Timed JSONL messages over pipes. Backend diagnostics stay in memory."""

import json
import os
import queue
import subprocess
import threading
from contextlib import contextmanager, suppress
from dataclasses import dataclass
from time import perf_counter

from reporting import CheckFailed

TIMEOUT = 190
SHUTDOWN_TIMEOUT = 10


@dataclass(frozen=True)
class Frame:
    at: float
    data: dict


class Wire:
    def __init__(self, proc):
        self.proc = proc
        self.frames = []
        self.incoming = queue.Queue()
        self.request_id = 0
        self.crashed = False

    def read(self):
        try:
            for line in self.proc.stdout:
                self.incoming.put((perf_counter(), line))
        finally:
            self.incoming.put(None)

    def drain_stderr(self):
        for line in self.proc.stderr:
            lower = line.lower()
            if any(marker in lower for marker in (b"panicked at", b"backend panic", b"werfault")):
                self.crashed = True

    def send(self, method, **params):
        self.request_id += 1
        line = json.dumps(
            {"id": self.request_id, "method": method, "params": params}, ensure_ascii=False
        )
        sent = perf_counter()
        try:
            self.proc.stdin.write(line.encode("utf-8") + b"\n")
            self.proc.stdin.flush()
        except OSError:
            raise CheckFailed("backend_pipe_closed") from None
        return self.request_id, sent

    def wait(self, match, *, start, deadline):
        while True:
            while start < len(self.frames):
                frame = self.frames[start]
                start += 1
                if frame.at <= deadline and match(frame.data):
                    return frame
            if perf_counter() >= deadline and self.incoming.empty():
                raise CheckFailed("wire_timeout")
            try:
                item = self.incoming.get(timeout=max(0, deadline - perf_counter()))
            except queue.Empty:
                raise CheckFailed("wire_timeout") from None
            if item is None:
                raise CheckFailed("backend_stdout_closed")
            at, line = item
            try:
                frame = json.loads(line)
                if not isinstance(frame, dict) or frame.get("type") not in {"response", "event"}:
                    raise ValueError
            except ValueError:
                raise CheckFailed("invalid_jsonl") from None
            self.frames.append(Frame(at, frame))
            if at > deadline:
                raise CheckFailed("wire_timeout")

    def result(self, request_id, *, start, deadline):
        response = self.wait(
            lambda frame: frame["type"] == "response" and frame.get("id") == request_id,
            start=start,
            deadline=deadline,
        ).data
        if "error" in response:
            raise CheckFailed(response["error"]["code"])
        return response["result"]

    def ask(self, method, *, timeout=TIMEOUT, **params):
        start = len(self.frames)
        request_id, sent = self.send(method, **params)
        try:
            return self.result(request_id, start=start, deadline=sent + timeout)
        except CheckFailed as exc:
            exc.details.setdefault("method", method)
            raise

    def event(self, names, *, start, match=lambda _: True, deadline=None):
        if deadline is None:
            deadline = perf_counter() + TIMEOUT
        return self.wait(
            lambda frame: frame["type"] == "event" and frame["name"] in names and match(frame),
            start=start,
            deadline=deadline,
        )


@contextmanager
def open_wire(command, root, env, *, children=None):
    with subprocess.Popen(
        [*command, "--root", str(root)],
        cwd=root,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    ) as proc:
        wire = Wire(proc)
        reader = threading.Thread(target=wire.read, daemon=True)
        stderr = threading.Thread(target=wire.drain_stderr, daemon=True)
        reader.start()
        stderr.start()
        body_failed = False
        try:
            if children is not None:
                children.add_root(proc, command[0].name.lower())
            yield wire
        except BaseException:
            body_failed = True
            raise
        finally:
            try:
                stopped = wire.ask("shutdown", timeout=SHUTDOWN_TIMEOUT)
                if stopped != {"closed": True}:
                    raise CheckFailed("shutdown_not_acknowledged")
                if proc.wait(timeout=SHUTDOWN_TIMEOUT) != 0:
                    raise CheckFailed("backend_exit_nonzero")
            except subprocess.TimeoutExpired:
                if not body_failed:
                    raise CheckFailed("backend_shutdown_timeout") from None
            except CheckFailed:
                if not body_failed:
                    raise
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                reader.join(SHUTDOWN_TIMEOUT)
                stderr.join(SHUTDOWN_TIMEOUT)
            if not body_failed:
                if reader.is_alive() or stderr.is_alive():
                    raise CheckFailed("backend_pipe_not_closed")
                if wire.crashed:
                    raise CheckFailed("backend_crash_diagnostic")


def backend_env(root, *, fake, agent_mode=None):
    env = dict(os.environ)
    env.pop("LC_FAKE_AGENT_MODE", None)
    if fake:
        for name in tuple(env):
            if name.lower().endswith("_proxy"):
                del env[name]
        env.pop("LC_ORT_DLL", None)
        for name in ("local", "roaming", "tmp"):
            (root / name).mkdir(exist_ok=True)
        env.update(
            APPDATA=str(root / "roaming"),
            LOCALAPPDATA=str(root / "local"),
            TEMP=str(root / "tmp"),
            TMP=str(root / "tmp"),
            NO_PROXY="127.0.0.1",
        )
        if agent_mode:
            env["LC_FAKE_AGENT_MODE"] = agent_mode
    return env


def resource_counts(pid):
    # PowerShell's Process object reads both Windows counts from the same process.
    command = (
        f"$p = Get-Process -Id {int(pid)} -ErrorAction Stop\n"
        "@{handles=$p.HandleCount; threads=$p.Threads.Count} | ConvertTo-Json -Compress"
    )
    powershell = os.path.join(
        os.environ["SystemRoot"], "System32", "WindowsPowerShell", "v1.0", "powershell.exe"
    )
    with suppress(subprocess.TimeoutExpired):
        result = subprocess.run(
            [powershell, "-NoProfile", "-NonInteractive", "-Command", command],
            capture_output=True,
            creationflags=subprocess.CREATE_NO_WINDOW,
            timeout=10,
            check=False,
        )
        if result.returncode == 0:
            return json.loads(result.stdout)
    raise CheckFailed("backend_resource_sample_failed")
