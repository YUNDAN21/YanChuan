"""Drive the Python and Rust JSONL backends with the same sequence of requests."""

import argparse
import json
import math
import os
import queue
import subprocess
import threading
from contextlib import closing, contextmanager, suppress
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic
from urllib.parse import parse_qs, urlsplit

from compare import decode_json, first_difference, has_wire_spacing, normalize, summarize

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PYTHON_BACKEND = REPO / "apps/desktop-backend/.venv/Scripts/python.exe"
SHUTDOWN_ID = "step2-compare-shutdown"


class CheckError(Exception):
    """A protocol assertion, process failure, or comparison failure."""


@dataclass(frozen=True)
class Backend:
    name: str
    command: tuple[str, ...]
    timeout: float

    def open(self, root):
        return Process(self, root)


def common_hello(frame, backend):
    """Check implementation-specific capabilities before comparing common fields."""
    result = frame.get("result")
    if not isinstance(result, dict):
        raise CheckError("hello 缺少对象结果")
    if backend == "Rust":
        if result.get("speakers") is not True:
            raise CheckError("Rust hello 缺少 speakers=true")
        return {**frame, "result": {key: val for key, val in result.items() if key != "speakers"}}
    if "speakers" in result:
        raise CheckError("Python hello 返回未声明的 speakers 能力")
    return frame


class Process:
    def __init__(self, backend, root):
        self.backend = backend
        self.root = root
        self.frames = []
        self.incoming = queue.Queue()
        self.event_cursor = 0
        self.sequence = 0
        self.secrets = set()
        self.eof_request = None
        self.hello_ids = []

    def __enter__(self):
        self.stderr = TemporaryFile()
        try:
            self._start()
        except BaseException:
            self.stderr.close()
            raise
        return self

    def _start(self):
        self.proc = subprocess.Popen(
            [*self.backend.command, "--root", str(self.root)],
            cwd=REPO,
            env={
                **os.environ,
                "PYTHONUTF8": "1",
                "PYTHONDONTWRITEBYTECODE": "1",
            },
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            for line in self.proc.stdout:
                self.incoming.put(line)
        except OSError as exc:
            self.incoming.put(exc)
        finally:
            self.incoming.put(None)

    def _receive(self, deadline):
        try:
            line = self.incoming.get(timeout=max(0, deadline - monotonic()))
        except queue.Empty:
            raise CheckError(f"{self.backend.name} 等待协议消息超时") from None
        if line is None:
            return None
        if isinstance(line, OSError):
            raise CheckError(f"{self.backend.name} 读取 stdout 失败")
        try:
            if not line.endswith(b"\n") or line.endswith(b"\r\n"):
                raise ValueError
            text = line[:-1].decode("utf-8")
            frame = decode_json(text)
            if not isinstance(frame, dict) or frame.get("type") not in ("response", "event"):
                raise ValueError
        except ValueError:
            raise CheckError(
                f"{self.backend.name} 第 {len(self.frames) + 1} 帧不是协议 JSONL"
            ) from None
        if not has_wire_spacing(text):
            raise CheckError(f"{self.backend.name} 第 {len(self.frames) + 1} 帧的分隔符或转义不符")
        if frame["type"] == "event":
            self.sequence += 1
            if type(frame.get("seq")) is not int or frame["seq"] != self.sequence:
                raise CheckError(f"{self.backend.name} 事件序号应为 {self.sequence}")
        common = frame
        if frame["type"] == "response" and frame.get("id") in self.hello_ids:
            self.hello_ids.remove(frame.get("id"))
            if "error" not in frame:
                common = common_hello(frame, self.backend.name)
        self.frames.append(common)
        return frame

    def submit(self, raw):
        self.event_cursor = len(self.frames)
        try:
            request = json.loads(raw)
        except ValueError:
            request = None
        self.track_keys(request)
        if isinstance(request, dict) and request.get("method") == "hello":
            self.hello_ids.append(request.get("id"))
        try:
            self.proc.stdin.write((raw + "\n").encode("utf-8"))
            self.proc.stdin.flush()
        except BrokenPipeError:
            raise CheckError(f"{self.backend.name} 在请求完成前关闭了 stdin") from None

    def receive_response(self):
        deadline = monotonic() + self.backend.timeout
        while (frame := self._receive(deadline)) is not None:
            if frame["type"] == "response":
                return frame
        raise CheckError(f"{self.backend.name} 在响应前退出（退出码 {self.proc.poll()}）")

    def track_keys(self, value):
        if isinstance(value, dict):
            for key, child in value.items():
                if key == "api_key" and isinstance(child, str) and child:
                    self.secrets.add(child.encode("utf-8"))
                else:
                    self.track_keys(child)
        elif isinstance(value, list):
            for child in value:
                self.track_keys(child)

    def send(self, raw):
        self.submit(raw)
        return self.receive_response()

    def submit_call(self, method, params=None, *, request_id=None):
        request = {"id": request_id or method, "method": method, "params": params or {}}
        self.submit(json.dumps(request, ensure_ascii=False, allow_nan=False))

    def call(self, method, params=None, *, request_id=None):
        self.submit_call(method, params, request_id=request_id)
        return self.receive_response()

    def wait_event(self, name):
        deadline = monotonic() + self.backend.timeout
        while True:
            for index in range(self.event_cursor, len(self.frames)):
                frame = self.frames[index]
                if frame["type"] == "event" and frame.get("name") == name:
                    self.event_cursor = index + 1
                    return
            self.event_cursor = len(self.frames)
            if self._receive(deadline) is None:
                raise CheckError(f"{self.backend.name} 在事件 {name} 到达前退出")

    def __exit__(self, exc_type, exc_value, traceback):
        try:
            if exc_type is None:
                if self.eof_request is None:
                    response = self.call("shutdown", request_id=SHUTDOWN_ID)
                    check_expected(response, {"id": SHUTDOWN_ID, "result": {"closed": True}})
                else:
                    self.submit(json.dumps(self.eof_request, ensure_ascii=False, allow_nan=False))
                self.proc.stdin.close()
                if self.eof_request is not None:
                    response = self.receive_response()
                    check_expected(response, {"id": self.eof_request["id"]})
                    if "result" not in response:
                        raise CheckError("stdin EOF 前排队的查询未完成")
                deadline = monotonic() + self.backend.timeout
                while self._receive(deadline) is not None:
                    pass
                if code := self.proc.wait(timeout=max(0, deadline - monotonic())):
                    raise CheckError(f"{self.backend.name} 退出码为 {code}")
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait(timeout=self.backend.timeout)
            with suppress(BrokenPipeError):
                self.proc.stdin.close()
            self.reader.join(timeout=self.backend.timeout)
            if self.reader.is_alive():
                raise CheckError(f"{self.backend.name} 退出后 stdout 仍未关闭")
            self.proc.stdout.close()
            with self.stderr:
                self.stderr.seek(0)
                diagnostics = self.stderr.read()
                if any(key in diagnostics for key in self.secrets):
                    raise CheckError(f"{self.backend.name} 的 stderr 包含测试密钥")


def check_expected(frame, expected):
    for key, value in expected.items():
        if key not in frame:
            raise CheckError(f"响应缺少 {key!r}")
        if difference := first_difference(value, frame[key], f"$[{key!r}]"):
            raise CheckError(difference)


def prepare_meetings(root):
    """Use the Python reference persistence APIs to seed ended meetings and silent WAVs."""
    from livecaptions_meetings import MeetingStore
    from livecaptions_meetings.recordings import MeetingRecording

    directories = {}
    for index, (name, title) in enumerate((("older", "较早的会议"), ("latest", "最近的会议"))):
        with closing(MeetingStore.create(root / "data/meetings", title)) as store:
            entry = store.append("fixture:1", 0.0, 1.25, "已确认的中文转写。")
            store.save_summary([entry], "这是已保存的总结。", "fixture")
            store.record_summary_error("用于核对的历史总结错误")
            store.set_status("ended", ended=True)
            directory = store.directory
            recording = MeetingRecording(directory, None)
            try:
                recording.append_pcm(b"\x00\x00" * 160)
            finally:
                recording.finish()
        # Stable relative sort order even when both UUIDs were generated in the same second.
        destination = directory.with_name(f"20260101T00000{index}Z-{directory.name[-8:]}")
        directory.rename(destination)
        directories[name] = destination
    return directories


CATALOG_KEY = "fixture-catalog-draft-key"


@contextmanager
def catalog_server(timeout):
    entered = threading.Event()
    release = threading.Event()
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            url = urlsplit(self.path)
            requests.append(
                (url.path, url.query, self.headers.get("Authorization") == f"Bearer {CATALOG_KEY}")
            )
            headers = {}
            status = 200
            if url.path == "/slow/models":
                entered.set()
                if not release.wait(timeout):
                    status = 500
                payload = {"data": [{"id": "slow-model"}]}
            elif url.path == "/v1/models":
                cursor = parse_qs(url.query).get("after")
                payload = (
                    {"data": [{"id": "alpha"}, {"id": "zeta"}], "has_more": False}
                    if cursor == ["cursor"]
                    else {"data": [{"id": "zeta"}], "has_more": True, "last_id": "cursor"}
                )
            elif url.path == "/invalid-id/models":
                payload = {"data": [{"id": CATALOG_KEY}]}
            else:
                payload = {"error": CATALOG_KEY}
                if url.path == "/redirect/models":
                    status, headers = 302, {"Location": "/unexpected/models"}
                elif url.path == "/challenge/models":
                    status, headers = (
                        403,
                        {"Content-Type": "text/html", "cf-mitigated": "challenge"},
                    )
                else:
                    status = 401
            body = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            with suppress(OSError):
                self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", entered, release, requests
        finally:
            release.set()
            server.shutdown()
            thread.join(timeout)


def compare_catalog_requests(process):
    timeout = process.backend.timeout
    with catalog_server(timeout) as (base, entered, release, requests):

        def catalog(path):
            return {"base_url": f"{base}/{path}", "api_key": CATALOG_KEY}

        process.submit_call("profiles.models", catalog("slow"), request_id="slow")
        if not entered.wait(timeout):
            raise CheckError("慢模型列表请求未到达回环服务")
        process.submit_call("profiles.models", catalog("v1"), request_id="paged")
        check_expected(process.call("models.list"), {"id": "models.list"})
        check_expected(process.call("session.stop"), {"id": "session.stop", "result": True})
        check_expected(process.call("snapshot"), {"id": "snapshot"})
        if requests != [("/slow/models", "", True)]:
            raise CheckError("模型列表队列未保持 FIFO 或认证头不符")
        release.set()
        check_expected(process.receive_response(), {"id": "slow", "result": ["slow-model"]})
        check_expected(process.receive_response(), {"id": "paged", "result": ["alpha", "zeta"]})
        for path, detail, code in (
            ("unauthorized", "认证失败，请检查 API 密钥", 401),
            ("challenge", "请求被网关或防护页面拦截，请检查服务端访问规则", 403),
            ("redirect", "服务请求失败", 302),
        ):
            check_expected(
                process.call("profiles.models", catalog(path), request_id=path),
                {
                    "error": {
                        "code": "request_failed",
                        "message": f"获取模型列表：{detail}（HTTP {code}）。",
                    }
                },
            )
        check_expected(
            process.call("profiles.models", catalog("invalid-id"), request_id="invalid-id"),
            {"error": {"code": "request_failed", "message": "API 返回了无效的模型 ID。"}},
        )
        expected = [
            ("/slow/models", "", True),
            ("/v1/models", "", True),
            ("/v1/models", "after=cursor", True),
            ("/unauthorized/models", "", True),
            ("/challenge/models", "", True),
            ("/redirect/models", "", True),
            ("/invalid-id/models", "", True),
        ]
        if requests != expected:
            raise CheckError("模型列表请求的分页、认证或重定向行为不符")


def _resolve_refs(value, bindings):
    if isinstance(value, dict):
        if set(value) == {"$ref"}:
            return bindings[value["$ref"]]
        return {key: _resolve_refs(item, bindings) for key, item in value.items()}
    if isinstance(value, list):
        return [_resolve_refs(item, bindings) for item in value]
    return value


def run_script(backend, script):
    with TemporaryDirectory(prefix="step2-jsonl-") as temporary:
        root = Path(temporary).resolve()
        lines = script.read_text(encoding="utf-8").split("\n")
        empty = bool(lines and lines[0] == '{"$empty":true}')
        directories = {} if empty else prepare_meetings(root)
        bindings = {name: str(path) for name, path in directories.items()}
        bindings["missing"] = str(root / "data" / "meetings" / "missing")
        bindings["outside"] = str(root / "outside")
        bindings["fixture_directory"] = str(root / "fixture-models")
        bindings["unsupported_file"] = str(root / "fixture.txt")
        Path(bindings["unsupported_file"]).write_bytes(b"not audio")
        with backend.open(root) as process:
            for number, line in enumerate(lines, 1):
                if not line.strip():
                    continue
                try:
                    # Forward ordinary lines verbatim, including invalid JSON and duplicate keys.
                    try:
                        step = json.loads(line)
                    except ValueError:
                        step = None
                    if not isinstance(step, dict):
                        process.send(line)
                    elif "$empty" in step and empty and number == 1:
                        continue
                    elif "$eof" in step:
                        if any(line.strip() for line in lines[number:]):
                            raise CheckError("$eof 须位于最后一条")
                        process.eof_request = step["$eof"]
                    elif "$catalog" in step:
                        compare_catalog_requests(process)
                    elif "$change_recording" in step:
                        recording = directories[step["$change_recording"]] / "recording.wav"
                        stat = recording.stat()
                        os.utime(recording, ns=(stat.st_atime_ns, stat.st_mtime_ns + 2_000_000_000))
                    elif "$wait" in step:
                        process.wait_event(step["$wait"])
                    elif "$export_block" in step:
                        export_block = directories["latest"] / "transcript.md.tmp"
                        if step["$export_block"]:
                            export_block.mkdir()
                        else:
                            export_block.rmdir()
                    elif "$send" in step:
                        request = _resolve_refs(step["$send"], bindings)
                        frame = process.send(
                            json.dumps(request, ensure_ascii=False, allow_nan=False)
                        )
                        check_expected(frame, step.get("$expect", {}))
                        for name, path in step.get("$save", {}).items():
                            value = frame
                            for key in path:
                                value = value[key]
                            bindings[name] = value
                    else:
                        process.send(line)
                except (CheckError, LookupError, OSError, ValueError) as exc:
                    raise CheckError(f"{script.name}:{number} [{backend.name}] {exc}") from None
        return process.frames, normalize(process.frames, root)


def backend_parser(description):
    parser = argparse.ArgumentParser(description=description)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true", help="仅用 Python 验证")
    mode.add_argument("--rust", type=Path, help="yanchuan-backend.exe 的路径")
    parser.add_argument("--native-library", type=Path, help="两后端共用的原生运行库路径")
    parser.add_argument("--ort-library", type=Path, help="Rust 的 ONNX Runtime DLL 路径")
    parser.add_argument("--timeout", type=float, default=15, help="单次等待的秒数，默认 15")
    return parser


def backends(parser, args):
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout 须为有限正数")
    for path in (PYTHON_BACKEND, args.rust, args.native_library, args.ort_library):
        if path is not None and not path.is_file():
            parser.error(f"找不到文件：{path}")
    shared = ("--native-library", str(args.native_library.resolve())) if args.native_library else ()
    python = Backend(
        "Python", (str(PYTHON_BACKEND), "-u", "-m", "livecaptions_backend", *shared), args.timeout
    )
    if args.self_test:
        return python, python
    ort = ("--ort-library", str(args.ort_library.resolve())) if args.ort_library else ()
    return python, Backend("Rust", (str(args.rust.resolve()), *shared, *ort), args.timeout)


def main():
    parser = backend_parser(__doc__)
    parser.add_argument("--script", type=Path, action="append", help="请求脚本，可重复指定")
    args = parser.parse_args()
    left, right = backends(parser, args)
    scripts = args.script or sorted((HERE / "scripts").glob("*.jsonl"))

    passed = 0
    for script in scripts:
        try:
            left_raw, expected = run_script(left, script)
            right_raw, actual = run_script(right, script)
            summary = f"{left.name} {summarize(left_raw)} / {right.name} {summarize(right_raw)}"
            if difference := first_difference(expected, actual):
                raise CheckError(f"{script.name} {summary}\n首处差异 {difference}")
        except (CheckError, OSError, subprocess.TimeoutExpired) as exc:
            print(f"失败 {exc}")
        else:
            passed += 1
            print(f"通过 {script.name} · {summary}")
    print(f"{passed}/{len(scripts)} 份脚本一致，所有后台子进程已退出。")
    return int(passed != len(scripts))


if __name__ == "__main__":
    raise SystemExit(main())
