"""Scripted loopback inference server. Preserve each POST as received."""

import json
import queue
import threading
import tomllib
from contextlib import contextmanager, suppress
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from time import monotonic

from processes import KEY, CheckError

ENDPOINTS = {
    "chat_completions": "/v1/chat/completions",
    "responses": "/v1/responses",
    "anthropic": "/v1/messages",
}
PHASE_MARKER = "查阅任务（JSON）：\n"
RUST_VERSION = tomllib.loads((Path(__file__).resolve().parents[2] / "Cargo.toml").read_text("utf-8"))[
    "workspace"
]["package"]["version"]
USER_AGENTS = {"YanChuan/0.3.0", f"YanChuan/{RUST_VERSION}"}


@dataclass
class Reply:
    protocol: str
    kind: str
    text: str | dict
    status: int = 200
    headers: tuple = ()
    raw: bool = False
    held: bool = False
    entered: threading.Event = field(default_factory=threading.Event)
    release: threading.Event = field(default_factory=threading.Event)
    done: threading.Event = field(default_factory=threading.Event)

    def allow(self, timeout):
        if not self.entered.wait(timeout):
            raise CheckError(f"假服务未收到 {self.kind} 请求")
        self.release.set()


def payload(protocol, text):
    if protocol == "chat_completions":
        return {"choices": [{"finish_reason": "stop", "message": {"content": text}}]}
    if protocol == "responses":
        return {
            "status": "completed",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }
            ],
        }
    return {
        "type": "message",
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": text}],
    }


def user_message(body, protocol):
    items = body["input"] if protocol == "responses" else body["messages"]
    content = items[-1]["content"]
    return content if isinstance(content, str) else content[0]["text"]


def classify(content):
    if PHASE_MARKER in content:
        return json.loads(content.rsplit(PHASE_MARKER, 1)[-1])["phase"]
    try:
        keys = json.loads(content)
    except json.JSONDecodeError:
        return "compression"
    if "new_transcript" in keys:
        return "summary"
    if "target_language" in keys:
        return "translation"
    return "compression"


class FakeAI:
    def __init__(self, timeout):
        self.steps = queue.Queue()
        self.timeout = timeout
        self.records = []
        self.problems = []
        self.active = []
        self.lock = threading.Lock()

    def __enter__(self):
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                fixture.handle(self)

            def do_GET(self):
                with fixture.lock:
                    fixture.problems.append("假 AI 服务收到未预期的 GET")
                self.send_error(405)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.origin = f"http://127.0.0.1:{self.server.server_port}"
        self.thread = threading.Thread(
            target=self.server.serve_forever, kwargs={"poll_interval": 0.03}
        )
        self.thread.start()
        return self

    def __exit__(self, *_):
        for step in self.active:
            step.release.set()
        self.server.shutdown()
        self.thread.join()
        self.server.server_close()

    def handle(self, handler):
        handler.connection.settimeout(self.timeout)
        step = None
        try:
            size = int(handler.headers["Content-Length"])
            if not 0 < size <= 4 * 1024 * 1024:
                raise CheckError("HTTP Content-Length 无效")
            data = handler.rfile.read(size)
            if len(data) != size:
                raise CheckError("HTTP 请求正文提前结束")
            with self.lock:
                self.records.append((handler.path, data))
                try:
                    step = self.steps.get_nowait()
                except queue.Empty:
                    raise CheckError("假 AI 服务收到未预期的 POST") from None
            if handler.path != ENDPOINTS[step.protocol]:
                raise CheckError(f"{step.kind} 的 HTTP 端点不符")
            checked = {
                "Accept": "application/json",
                "Content-Type": "application/json",
            }
            if step.protocol == "anthropic":
                checked.update({"x-api-key": KEY, "anthropic-version": "2023-06-01"})
                unwanted = "Authorization"
            else:
                checked["Authorization"] = f"Bearer {KEY}"
                unwanted = "x-api-key"
            if (
                any(handler.headers.get(k) != v for k, v in checked.items())
                or handler.headers.get("User-Agent") not in USER_AGENTS
                or unwanted in handler.headers
            ):
                raise CheckError(f"{step.kind} 的 HTTP 头不符")
            body = json.loads(data)
            content = user_message(body, step.protocol)
            if body.get("stream") is not False or classify(content) != step.kind:
                raise CheckError(f"预期非流式 {step.kind} 请求")
            step.entered.set()
            if step.held and not step.release.wait(self.timeout):
                raise CheckError(f"{step.kind} 的响应门闩未释放")
            text = (
                json.dumps(step.text, ensure_ascii=False)
                if isinstance(step.text, dict)
                else step.text
            )
            data = (
                text.encode("utf-8")
                if step.raw
                else json.dumps(payload(step.protocol, text), ensure_ascii=False).encode("utf-8")
            )
            handler.send_response(step.status)
            if not any(key.lower() == "content-type" for key, _ in step.headers):
                handler.send_header("Content-Type", "application/json")
            for key, value in step.headers:
                handler.send_header(key, value)
            handler.send_header("Content-Length", str(len(data)))
            handler.end_headers()
            with suppress(OSError):
                handler.wfile.write(data)
        except (CheckError, KeyError, ValueError, TypeError, IndexError, OSError) as exc:
            with self.lock:
                self.problems.append(
                    str(exc) if isinstance(exc, CheckError) else type(exc).__name__
                )
            with suppress(OSError):
                handler.send_error(500)
        finally:
            if step is not None:
                step.done.set()

    def add(self, protocol, kind, text, **options):
        step = Reply(protocol, kind, text, **options)
        self.active.append(step)
        self.steps.put(step)
        return step

    @contextmanager
    def capture(self):
        if self.active:
            raise CheckError("前一个 HTTP 脚本尚未结束")
        self.records = []
        self.problems = []
        try:
            yield self.records
            deadline = monotonic() + self.timeout
            for step in self.active:
                if not step.done.wait(max(0, deadline - monotonic())):
                    raise CheckError(f"HTTP 脚本未完成 {step.kind}")
            if self.problems:
                raise CheckError("；".join(self.problems))
        finally:
            for step in self.active:
                step.release.set()
            self.active.clear()
