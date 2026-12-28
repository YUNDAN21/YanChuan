"""Run real, offline ASR from a relocated Rust bundle without opening audio devices."""

import argparse
import ctypes
import json
import os
import queue
import stat
import subprocess
import threading
import time
from ctypes import wintypes
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
STEP4 = ROOT / "work/rust/step4"
PUBLIC_SAMPLES = ROOT / "data/samples"
REQUIRED_MODELS = {"qwen-0.6b", "silero", "smart-turn"}
BACKEND = Path("backend/yanchuan-backend.exe")
RUNTIME_DLLS = (Path("backend/native/crispasr.dll"), Path("backend/onnxruntime.dll"))
MODEL_SUFFIXES = {".gguf", ".onnx", ".safetensors", ".pt", ".pth", ".ckpt"}


def guarded_child(path, root):
    """Require a strict descendant and reject Windows reparse points on its path."""
    path = Path(os.path.abspath(path))
    root = Path(os.path.abspath(root))
    if path == root or not path.is_relative_to(root):
        raise ValueError(f"Path must be below {root}")
    for part in path.relative_to(root).parts:
        if part.endswith((" ", ".")) or any(char in part for char in ':*?"<>|'):
            raise ValueError("Invalid path component")
    for candidate in (*reversed(path.parents), path):
        try:
            info = candidate.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(info.st_mode) or (
            getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        ):
            raise ValueError(f"Linked path is outside the experiment contract: {candidate}")
    return path


def clean_environment(parent, data_root):
    """Pass Windows essentials and a private profile, with no inherited runtime overrides."""
    source = {name.upper(): value for name, value in parent.items()}
    windows = Path(source["SYSTEMROOT"])
    home = data_root / "profile"
    return {
        "SYSTEMROOT": str(windows),
        "WINDIR": str(windows),
        "PATH": os.pathsep.join((str(windows / "System32"), str(windows))),
        "LOCALAPPDATA": str(home / "Local"),
        "APPDATA": str(home / "Roaming"),
        "USERPROFILE": str(home),
        "TEMP": str(home / "Temp"),
        "TMP": str(home / "Temp"),
    }


def disjoint(path, other):
    if path.is_relative_to(other) or other.is_relative_to(path):
        raise ValueError("Experiment output must be separate from its inputs")


def check_bundle_assets(package):
    def inaccessible(error):
        raise error

    for directory, subdirs, files in package.walk(on_error=inaccessible):
        for name in (*subdirs, *files):
            path = directory / name
            if path.is_symlink() or path.is_junction():
                raise ValueError(f"Portable payload contains a link: {path.relative_to(package)}")
            if path.suffix.lower() in MODEL_SUFFIXES:
                raise ValueError(f"Portable payload contains a model: {path.relative_to(package)}")


class JobAccounting(ctypes.Structure):
    _fields_ = [
        ("total_user_time", ctypes.c_int64),
        ("total_kernel_time", ctypes.c_int64),
        ("period_user_time", ctypes.c_int64),
        ("period_kernel_time", ctypes.c_int64),
        ("page_faults", wintypes.DWORD),
        ("total_processes", wintypes.DWORD),
        ("active_processes", wintypes.DWORD),
        ("terminated_processes", wintypes.DWORD),
    ]


class ProcessJob:
    """Track only the process launched here and its descendants."""

    def __enter__(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        handle, dword, pointer = wintypes.HANDLE, wintypes.DWORD, ctypes.c_void_p
        for name, arguments, result in (
            ("CreateJobObjectW", [pointer, wintypes.LPCWSTR], handle),
            ("AssignProcessToJobObject", [handle, handle], wintypes.BOOL),
            (
                "QueryInformationJobObject",
                [handle, ctypes.c_int, pointer, dword, pointer],
                wintypes.BOOL,
            ),
            ("TerminateJobObject", [handle, wintypes.UINT], wintypes.BOOL),
            ("CloseHandle", [handle], wintypes.BOOL),
            ("OpenProcess", [dword, wintypes.BOOL, dword], handle),
        ):
            function = getattr(kernel, name)
            function.argtypes, function.restype = arguments, result
        self.kernel = kernel
        self.handle = self.checked(kernel.CreateJobObjectW(None, None))
        return self

    @staticmethod
    def checked(result):
        if not result:
            raise ctypes.WinError(ctypes.get_last_error())
        return result

    def attach(self, pid):
        # AssignProcessToJobObject needs PROCESS_SET_QUOTA | PROCESS_TERMINATE.
        process = self.checked(self.kernel.OpenProcess(0x0101, False, pid))
        try:
            self.checked(self.kernel.AssignProcessToJobObject(self.handle, process))
        finally:
            self.kernel.CloseHandle(process)

    def active_processes(self):
        accounting = JobAccounting()
        self.checked(
            self.kernel.QueryInformationJobObject(
                self.handle, 1, ctypes.byref(accounting), ctypes.sizeof(accounting), None
            )
        )
        return accounting.active_processes

    def __exit__(self, *exc):
        try:
            self.terminate()
        finally:
            self.kernel.CloseHandle(self.handle)

    def terminate(self):
        if self.active_processes():
            self.checked(self.kernel.TerminateJobObject(self.handle, 1))


class Protocol:
    def __init__(self, process):
        self.process = process
        self.events = []
        self.messages = queue.Queue()
        self.identifier = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        try:
            for line in self.process.stdout:
                row = json.loads(line)
                if not isinstance(row, dict) or row.get("type") not in {"response", "event"}:
                    raise ValueError("Malformed JSON Lines envelope")
                self.messages.put(row)
        except (ValueError, OSError):
            self.messages.put(RuntimeError("Invalid stdout from packaged backend"))
        finally:
            self.messages.put(EOFError("Packaged backend closed stdout"))

    def receive(self, deadline):
        try:
            message = self.messages.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty as exc:
            raise TimeoutError("Timed out waiting for packaged backend") from exc
        if isinstance(message, Exception):
            raise message
        if message["type"] == "event":
            self.events.append(message)
        return message

    def call(self, method, **params):
        self.identifier += 1
        request = {"id": self.identifier, "method": method, "params": params}
        self.process.stdin.write(json.dumps(request) + "\n")
        self.process.stdin.flush()
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            message = self.receive(deadline)
            if message["type"] == "response" and message.get("id") == self.identifier:
                if "error" in message:
                    code = message["error"].get("code", "request_failed")
                    raise RuntimeError(f"Packaged backend rejected {method} ({code})")
                return message["result"]
        raise TimeoutError(f"Timed out waiting for {method}")

    def finish(self, session_id):
        deadline = time.monotonic() + 600
        index = 0
        while time.monotonic() < deadline:
            for event in self.events[index:]:
                if event.get("session_id") == session_id and event.get("name") == "finished":
                    return
            index = len(self.events)
            self.receive(deadline)
        raise TimeoutError("Silent PCM session did not finish")

    def check_stdout_closed(self):
        self.reader.join(timeout=5)
        while True:
            try:
                message = self.messages.get_nowait()
            except queue.Empty as exc:
                raise RuntimeError("Backend stdout did not close after exit") from exc
            if isinstance(message, EOFError):
                return
            if isinstance(message, Exception):
                raise message


def loaded_modules(pid, data, env):
    powershell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    result = subprocess.run(
        [
            str(powershell),
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            (
                "$ErrorActionPreference='Stop'; "
                "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); "
                f"@(Get-Process -Id {pid} -Module | ForEach-Object FileName) "
                "| ConvertTo-Json -Compress"
            ),
        ],
        cwd=data,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
        timeout=30,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    modules = json.loads(result.stdout)
    return [Path(name) for name in (modules if isinstance(modules, list) else [modules])]


def check_runtime_modules(package, modules):
    expected = {(package / dll).resolve(strict=True) for dll in RUNTIME_DLLS}
    names = {dll.name for dll in RUNTIME_DLLS}
    observed = {path.resolve(strict=True) for path in modules if path.name.lower() in names}
    if observed != expected:
        raise RuntimeError("Expected both runtime DLLs to be loaded exclusively from the bundle")
    if any(
        path.name.lower().startswith("python") and path.suffix.lower() == ".dll" for path in modules
    ):
        raise RuntimeError("Rust backend loaded a Python runtime DLL")
    return sorted(path.relative_to(package).as_posix() for path in observed)


def verify_session(protocol, model_store, device):
    hello = protocol.call("hello")
    configuration = hello["configuration"]
    profiles = configuration.get("api_profiles", [])
    if (
        hello["protocol"] != 1
        or configuration["api_key"]
        or configuration["model"]
        or any(profile["api_key"] or profile["model"] for profile in profiles)
        or protocol.call("meetings.list")
        or any(asset["ready"] for asset in protocol.call("models.list")["assets"])
    ):
        raise RuntimeError("Backend did not start with empty configuration and no model assets")

    inventory = protocol.call(
        "models.configure",
        selected_model="qwen-0.6b",
        source="huggingface",
        directory=str(model_store),
        device=device,
    )
    available = {
        asset["id"]
        for asset in inventory["assets"]
        if asset["ready"] and Path(asset["path"]).resolve().is_relative_to(model_store)
    }
    if missing := REQUIRED_MODELS - available:
        raise RuntimeError(
            f"Read-only model store is missing ready assets: {', '.join(sorted(missing))}"
        )

    protocol.call("schedule.set", minutes=5, automatic=False)
    protocol.call("captions.configure", enabled=False, display_mode="original")
    session = protocol.call(
        "session.start",
        mode="meeting",
        title="Portable Rust PCM verification",
        selection={"source": "system", "language": "zh"},
    )
    protocol.finish(session["session_id"])
    snapshot = protocol.call("snapshot")
    entries = (snapshot.get("meeting") or {}).get("entries", [])
    if snapshot["state"] != "ended" or not any(entry["text"].strip() for entry in entries):
        raise RuntimeError("Silent PCM meeting did not end with a non-empty transcription")
    return len(entries)


def verify(package, data, model_store, audio, device):
    env = clean_environment(os.environ, data)
    for key in ("LOCALAPPDATA", "APPDATA", "TEMP"):
        Path(env[key]).mkdir(parents=True, exist_ok=True)
    with ProcessJob() as job, (data / "stderr.log").open("w", encoding="utf-8") as stderr:
        process = subprocess.Popen(
            [str(package / BACKEND), "--root", str(data), "--verify-pcm", str(audio)],
            cwd=data,
            env=env,
            encoding="utf-8",
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=stderr,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        try:
            job.attach(process.pid)
            protocol = Protocol(process)
            entries = verify_session(protocol, model_store, device)
            modules = check_runtime_modules(package, loaded_modules(process.pid, data, env))
            if protocol.call("shutdown") != {"closed": True}:
                raise RuntimeError("Backend did not acknowledge shutdown")
            if process.wait(timeout=30) != 0 or job.active_processes():
                raise RuntimeError("Packaged backend or its descendants did not exit cleanly")
            protocol.check_stdout_closed()
        finally:
            job.terminate()
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
            process.stdin.close()
            process.stdout.close()
    return {
        "success": True,
        "silent": True,
        "device_opened": False,
        "protocol_clean": True,
        "configuration_empty": True,
        "bundled_models": False,
        "backend_exit_code": 0,
        "remaining_processes": 0,
        "entries": entries,
        "loaded_modules": modules,
    }


def run(args):
    package = args.package.resolve(strict=True)
    if not any(package.is_relative_to(root) and package != root for root in (STEP4, ROOT / "dist")):
        raise ValueError("Use a portable payload inside work/rust/step4 or dist")
    for relative in (BACKEND, *RUNTIME_DLLS):
        if not guarded_child(package / relative, package).is_file():
            raise FileNotFoundError(package / relative)
    check_bundle_assets(package)
    model_store = args.model_store.resolve(strict=True)
    if not model_store.is_dir():
        raise ValueError("--model-store must point to an existing model directory")
    audio = guarded_child(args.audio, PUBLIC_SAMPLES)
    if not audio.is_file() or audio.suffix.lower() not in {".wav", ".flac"}:
        raise ValueError("--audio must be a public WAV or FLAC sample")
    data = guarded_child(args.data_root, STEP4)
    report = guarded_child(args.report, STEP4)
    for output in (data, report):
        for source in (package, model_store, PUBLIC_SAMPLES):
            disjoint(output, source)
    if report.is_relative_to(data) and (report.parent != data or report.suffix.lower() != ".json"):
        raise ValueError("A report inside --data-root must be a top-level JSON file")
    data.mkdir(parents=True, exist_ok=False)
    report.parent.mkdir(parents=True, exist_ok=True)
    with report.open("x", encoding="utf-8") as stream:
        try:
            result = verify(package, data, model_store, audio, args.device)
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            json.dump({"success": False, "failure_type": type(exc).__name__}, stream, indent=2)
            raise
        json.dump(result, stream, indent=2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", required=True, type=Path)
    parser.add_argument("--data-root", required=True, type=Path)
    parser.add_argument("--model-store", required=True, type=Path)
    parser.add_argument("--audio", type=Path, default=PUBLIC_SAMPLES / "asr_zh.wav")
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--device", default="vulkan")
    args = parser.parse_args()
    try:
        run(args)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        parser.exit(1, f"Verification failed: {exc}\n")
    print("PASS: bundled CrispASR and ONNX Runtime, silent PCM recognition and clean exit")


if __name__ == "__main__":
    main()
