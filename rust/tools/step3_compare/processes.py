"""Isolated JSONL backend processes with Windows child and stderr checks."""

import ctypes as c
import json
import os
import re
import shutil
import subprocess
import sys
import threading
from collections import defaultdict
from contextlib import ExitStack, contextmanager
from ctypes import wintypes as w
from dataclasses import dataclass
from decimal import Decimal
from functools import cache
from pathlib import Path
from time import monotonic, sleep

sys.path.insert(1, str(Path(__file__).resolve().parents[1] / "step2_compare"))

import compare as step2_compare
from run_script import Backend, CheckError, Process, backend_parser, backends

first_difference = step2_compare.first_difference

KEY = "sk-test-fake-01"
CRASH = re.compile(
    rb"panicked at|\bpanic\b|werfault|fatal python error|stack backtrace", re.IGNORECASE
)
AGENT_NAMES = {"codex.exe", "agy.exe", "lc-fake-agent.exe"}
WERFAULT_NAMES = {"werfault.exe", "werfaultsecure.exe"}
TERMINATE_PROCESS = 0x0001
QUERY_PROCESS = 0x1000
SYNCHRONIZE = 0x100000
FILETIME_SECOND = 10_000_000
CONSOLE_GRACE = 3 * FILETIME_SECOND


class UnicodeString(c.Structure):
    _fields_ = [("length", w.USHORT), ("capacity", w.USHORT), ("buffer", c.c_void_p)]


class SystemProcessEntry(c.Structure):
    # Prefix of SystemProcessInformation (class 5); the SDK reserves the time slots.
    _fields_ = [
        ("next_offset", w.ULONG),
        ("thread_count", w.ULONG),
        ("reserved", c.c_byte * 24),
        ("created", c.c_int64),
        ("user_time", c.c_int64),
        ("kernel_time", c.c_int64),
        ("name", UnicodeString),
        ("priority", w.LONG),
        ("pid", c.c_size_t),
        ("parent_pid", c.c_size_t),
    ]


@cache
def api(name, restype, *argtypes, library="kernel32"):
    function = getattr(c.WinDLL(library, use_last_error=True), name)
    function.restype, function.argtypes = restype, argtypes
    return function


def filetime(value):
    return (value.dwHighDateTime << 32) | value.dwLowDateTime


def system_time():
    now = w.FILETIME()
    api("GetSystemTimePreciseAsFileTime", None, c.POINTER(w.FILETIME))(c.byref(now))
    return filetime(now)


def inventory():
    query = api(
        "NtQuerySystemInformation",
        w.LONG,
        w.ULONG,
        c.c_void_p,
        w.ULONG,
        c.POINTER(w.ULONG),
        library="ntdll",
    )
    size = 1024 * 1024
    while True:
        buffer = c.create_string_buffer(size)
        used = w.ULONG()
        status = query(5, buffer, size, c.byref(used))
        if status == -1073741820:  # STATUS_INFO_LENGTH_MISMATCH
            size = max(used.value, size * 2)
        elif status < 0:
            raise OSError(f"NtQuerySystemInformation: 0x{status & 0xFFFFFFFF:08x}")
        else:
            break

    processes = {}
    offset = 0
    while offset + c.sizeof(SystemProcessEntry) <= used.value:
        entry = SystemProcessEntry.from_buffer(buffer, offset)
        if entry.pid and entry.name.buffer:
            name = c.wstring_at(entry.name.buffer, entry.name.length // c.sizeof(w.WCHAR))
            identity = ProcessIdentity(entry.pid, entry.created)
            processes[identity] = (entry.parent_pid, name.lower())
        if not entry.next_offset:
            return processes
        offset += entry.next_offset
    raise OSError("SystemProcessInformation ended inside a process entry")


@contextmanager
def open_process(pid, access):
    handle = api("OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)(access, False, pid)
    try:
        yield handle
    finally:
        if handle:
            api("CloseHandle", w.BOOL, w.HANDLE)(handle)


def process_times(handle):
    stamps = [w.FILETIME() for _ in range(4)]
    stamp_pointer = c.POINTER(w.FILETIME)
    query = api("GetProcessTimes", w.BOOL, w.HANDLE, *(stamp_pointer,) * 4)
    if not query(handle, *(c.byref(stamp) for stamp in stamps)):
        raise c.WinError(c.get_last_error())
    return filetime(stamps[0]), filetime(stamps[1])


def exit_time(handle):
    status = api("WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)(handle, 0)
    if status == 0x102:  # WAIT_TIMEOUT
        return None
    if status != 0:  # WAIT_OBJECT_0
        raise c.WinError(c.get_last_error())
    return process_times(handle)[1]


def image_path(handle):
    name = c.create_unicode_buffer(32768)
    size = w.DWORD(len(name))
    query = api(
        "QueryFullProcessImageNameW",
        w.BOOL,
        w.HANDLE,
        w.DWORD,
        w.LPWSTR,
        c.POINTER(w.DWORD),
    )
    return Path(name.value) if query(handle, 0, name, c.byref(size)) else None


@dataclass(frozen=True)
class ProcessIdentity:
    pid: int
    created: int


@dataclass
class TrackedProcess:
    identity: ProcessIdentity
    name: str
    handle: int | None
    parent_pid: int | None
    parent: "TrackedProcess | None" = None

    def can_parent(self, identity, current):
        if identity.created < self.identity.created:
            return False
        if self.handle is None:
            return self.identity in current
        ended = exit_time(self.handle)
        return ended is None or identity.created <= ended

    def chain(self):
        chain = [f"{self.name} (PID {self.identity.pid}, 创建 {self.identity.created})"]
        process = self
        while process.parent is not None:
            process = process.parent
            chain.append(f"{process.name} (PID {process.identity.pid})")
        if process.parent_pid is not None:
            chain.append(f"父 PID {process.parent_pid}（身份未确认）")
        return " <- ".join(chain)

    def console_agent(self):
        if self.name == "conhost.exe":
            ancestor = self.parent
            while ancestor is not None:
                if ancestor.name in AGENT_NAMES:
                    return ancestor
                ancestor = ancestor.parent
        return None


class Children:
    def __init__(self, directory, backend):
        self.directory = directory
        self.backend = backend.lower()
        self.handles = ExitStack()
        self.owned = {}
        self.errors = set()
        self.lock = threading.Lock()
        self.stop = threading.Event()

    def __enter__(self):
        self.baseline = {
            identity for identity, (_, name) in inventory().items() if name in WERFAULT_NAMES
        }
        self.monitor = threading.Thread(target=self.watch)
        self.monitor.start()
        return self

    def add_root(self, proc, name):
        # Popen retains this Windows handle even if the process exits before the first scan.
        identity = ProcessIdentity(proc.pid, process_times(proc._handle)[0])
        with self.lock:
            self.owned[identity] = TrackedProcess(identity, name, proc._handle, None)

    def watch(self):
        while not self.stop.wait(0.05):
            try:
                self.scan()
            except OSError:
                self.errors.add("无法读取进程清单")

    def track(self, identity, name, parent_pid, parent):
        with ExitStack() as candidate:
            handle = candidate.enter_context(
                open_process(identity.pid, QUERY_PROCESS | SYNCHRONIZE)
            )
            if handle and process_times(handle)[0] != identity.created:
                handle = None
            if parent is None:
                path = image_path(handle) if handle else None
                if path is None or not path.is_relative_to(self.directory):
                    return None
            if handle:
                self.handles.enter_context(candidate.pop_all())
            child = TrackedProcess(identity, name, handle, parent_pid, parent)
            self.owned[identity] = child
            return child

    def scan(self):
        with self.lock:
            current = inventory()
            by_parent = defaultdict(list)
            for identity, (parent_pid, name) in current.items():
                if name in WERFAULT_NAMES and identity not in self.baseline:
                    self.errors.add(
                        f"运行期间出现 Windows 错误报告进程 {name} (PID {identity.pid})"
                    )
                by_parent[parent_pid].append((identity, name))

            self.scan_descendants(list(self.owned.values()), by_parent, current)
            orphans = []
            for identity, (parent_pid, name) in current.items():
                if (
                    identity not in self.owned
                    and name in AGENT_NAMES
                    and (child := self.track(identity, name, parent_pid, None))
                ):
                    orphans.append(child)
            self.scan_descendants(orphans, by_parent, current)
            # A protected entry that disappeared has exited, but its exit time is unknown.
            return {
                identity: exit_time(child.handle)
                if child.handle
                else (None if identity in current else 0)
                for identity, child in self.owned.items()
            }

    def scan_descendants(self, pending, by_parent, current):
        while pending:
            parent = pending.pop()
            parent_pid = parent.identity.pid
            for identity, name in by_parent[parent_pid]:
                if not parent.can_parent(identity, current):
                    continue
                child = self.owned.get(identity)
                if child is None:
                    pending.append(self.track(identity, name, parent_pid, parent))
                elif child.parent is None and child.parent_pid == parent_pid:
                    child.parent = parent

    def wait_agent(self, timeout, *, running=True):
        deadline = monotonic() + timeout
        while monotonic() < deadline:
            states = self.scan()
            active = any(
                ended is None and self.owned[identity].name in AGENT_NAMES
                for identity, ended in states.items()
            )
            if active == running:
                return
            sleep(0.02)
        state = "启动" if running else "退出"
        raise CheckError(f"等待假 Agent {state}超时")

    def __exit__(self, *_):
        self.stop.set()
        self.monitor.join()
        with self.handles:
            self.check_exit()
        if self.errors:
            raise CheckError(f"[{self.backend}] " + "；".join(sorted(self.errors)))

    def check_exit(self):
        ordinary_deadline = monotonic() + 0.5
        while True:
            now = system_time()
            ordinary_expired = monotonic() >= ordinary_deadline
            states = self.scan()
            live = {identity for identity, ended in states.items() if ended is None}
            failed = set()
            for identity, ended in states.items():
                child = self.owned[identity]
                agent = child.console_agent()
                agent_ended = states.get(agent.identity) if agent else None
                if child.handle is not None and agent_ended:
                    if (now if ended is None else ended) > agent_ended + CONSOLE_GRACE:
                        failed.add(identity)
                elif ended is None and ordinary_expired:
                    failed.add(identity)
            if failed or not live:
                break
            sleep(0.025)
        if failed:
            for identity in failed:
                self.errors.add(f"后台退出后子进程超时：{self.owned[identity].chain()}")
            for identity in live:
                with open_process(identity.pid, QUERY_PROCESS | TERMINATE_PROCESS) as handle:
                    if handle and process_times(handle)[0] == identity.created:
                        api("TerminateProcess", w.BOOL, w.HANDLE, w.UINT)(handle, 1)
            deadline = monotonic() + 3
            while any(ended is None for ended in self.scan().values()) and monotonic() < deadline:
                sleep(0.025)


def stage_agents(root, executable):
    directory = root / "fake-agents"
    directory.mkdir()
    for name in ("codex.exe", "agy.exe"):
        shutil.copyfile(executable, directory / name)
    return directory


class Wire(Process):
    def __init__(self, backend, root, children, agents, mode=None):
        super().__init__(backend, root)
        self.children = children
        self.agents = agents
        self.mode = mode
        self.secrets.add(KEY.encode())
        self.raw_lines = []
        self.stderr_markers = []

    def _start(self):
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.lower().endswith("_proxy") and key != "LC_FAKE_AGENT_MODE"
        }
        for name in ("local", "roaming", "tmp"):
            (self.root / name).mkdir(exist_ok=True)
        env.update(
            PATH=os.pathsep.join((str(self.agents), str(Path(env["SYSTEMROOT"]) / "System32"))),
            APPDATA=str(self.root / "roaming"),
            LOCALAPPDATA=str(self.root / "local"),
            TEMP=str(self.root / "tmp"),
            TMP=str(self.root / "tmp"),
            NO_PROXY="127.0.0.1",
            PYTHONUTF8="1",
            PYTHONDONTWRITEBYTECODE="1",
        )
        if self.mode:
            env["LC_FAKE_AGENT_MODE"] = self.mode
        self.proc = subprocess.Popen(
            [*self.backend.command, "--root", str(self.root)],
            cwd=self.root,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
        )
        self.children.add_root(self.proc, Path(self.backend.command[0]).name.lower())
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            for line in self.proc.stdout:
                self.raw_lines.append(line)
                self.incoming.put(line)
        except OSError as exc:
            self.incoming.put(exc)
        finally:
            self.incoming.put(None)

    def _receive(self, deadline):
        frame = super()._receive(deadline)
        if frame is not None:
            self._check_secrets(frame)
            if frame.get("name") == "progress":
                payload = frame["payload"]
                seconds = payload.get("seconds")
                python_zero = (
                    self.backend.name == "Python" and type(seconds) is int and seconds == 0
                )
                if not (python_zero or (type(seconds) is Decimal and seconds >= 0)):
                    raise CheckError("startup progress.seconds 须为非负浮点数")
                if payload.get("state") == "started" and seconds != 0:
                    raise CheckError("startup 起始时长须为零")
            raw = self.raw_lines[len(self.frames) - 1]
            try:
                canonical = json.dumps(json.loads(raw), ensure_ascii=False, allow_nan=False) + "\n"
            except ValueError:
                canonical = ""
            if canonical.encode() != raw:
                raise CheckError(f"第 {len(self.frames)} 帧的 JSON 数字写法不符")
        return frame

    def _check_secrets(self, frame):
        def editor(value):
            return {
                key: (
                    None
                    if key == "api_key"
                    else [editor(profile) for profile in child]
                    if key == "api_profiles"
                    else child
                )
                for key, child in value.items()
            }

        def leaked(value):
            if isinstance(value, dict):
                return any(leaked(key) or leaked(child) for key, child in value.items())
            if isinstance(value, list):
                return any(map(leaked, value))
            return isinstance(value, str) and any(key in value.encode() for key in self.secrets)

        visible = frame
        if frame["type"] == "event" and frame["name"] == "configuration":
            visible = {**frame, "payload": editor(frame["payload"])}
        elif frame["type"] == "response" and "result" in frame:
            if frame["id"] == "hello":
                result = frame["result"]
                visible = {
                    **frame,
                    "result": {**result, "configuration": editor(result["configuration"])},
                }
            elif frame["id"] == "configuration.get":
                visible = {**frame, "result": editor(frame["result"])}
        if leaked(visible):
            raise CheckError("协议暴露了测试密钥")

    def expect(self, name, predicate=lambda _: True, *, start=0):
        deadline = monotonic() + self.backend.timeout
        index = start
        while True:
            for frame in self.frames[index:]:
                if (
                    frame["type"] == "event"
                    and frame["name"] == name
                    and predicate(frame["payload"])
                ):
                    return frame["payload"]
            index = len(self.frames)
            if self._receive(deadline) is None:
                raise CheckError(f"等待事件 {name} 时后台退出")

    def ask(self, method, error=None, **params):
        response = self.call(method, params)
        if response["id"] != method:
            raise CheckError(f"{method} 的响应 ID 不符")
        if error is None:
            if "result" not in response:
                problem = response["error"]
                raise CheckError(f"{method} 返回 {problem['code']} / {problem['message']}")
            return response["result"]
        expected = {"code": "request_failed", "message": error}
        if difference := first_difference(expected, response.get("error")):
            raise CheckError(f"{method} 错误响应不符 {difference}")
        return response["error"]

    def __exit__(self, *exc):
        with os.fdopen(os.dup(self.stderr.fileno()), "rb") as diagnostics:
            try:
                super().__exit__(*exc)
            finally:
                diagnostics.seek(0)
                data = diagnostics.read()
                if CRASH.search(data):
                    raise CheckError("后台 stderr 包含 panic 或崩溃诊断")
                if exc[0] is None and any(marker not in data for marker in self.stderr_markers):
                    raise CheckError("后台缺少假 Agent 已收到正文增量的诊断")


@contextmanager
def open_wire(backend, root, agents, *, native=None, mode=None):
    command = backend.command
    if native:
        command = (*command, "--native-library", str(native), "--device", "cpu")
    with (
        Children(agents, backend.name) as children,
        Wire(Backend(backend.name, command, backend.timeout), root, children, agents, mode) as wire,
    ):
        yield wire


def parser_and_backends(description, configure=lambda _: None):
    parser = backend_parser(description)
    parser.add_argument("--fake-agent", type=Path, default=os.environ.get("LC_FAKE_AGENT_EXE"))
    configure(parser)
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("此对照需要 Windows")
    executable = args.fake_agent
    if (
        not executable
        or not executable.is_absolute()
        or executable.name != "lc-fake-agent.exe"
        or not executable.is_file()
    ):
        parser.error("--fake-agent 或 LC_FAKE_AGENT_EXE 须指向已构建的 lc-fake-agent.exe 绝对路径")
    args.fake_agent = executable.resolve()
    api("SetErrorMode", w.UINT, w.UINT)(0x8003)
    return args, backends(parser, args)
