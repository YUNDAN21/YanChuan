"""Adapt the Step 3 fixtures to the live probe scenarios."""

import json
import queue
from contextlib import contextmanager

from fake_http import FakeAI, Reply
from fixtures import media, native_fixture, profile
from processes import KEY, CheckError, stage_agents
from reporting import CheckFailed
from settings import MEETING_SETTINGS

PROTOCOL = "chat_completions"
FAKE_ANSWER = {"text": "模拟回答。", "citations": [0]}


def fake_media(root):
    audio, model = media(root)
    try:
        native = native_fixture(root / "native-fixture")
    except CheckError:
        raise CheckFailed("fake_native_build_failed") from None
    return audio, model, native


def fake_agents(root, executable):
    directory = stage_agents(root, executable)
    for name in ("codex", "agy"):
        fake_reply(directory / f"{name}.exe", json.dumps(FAKE_ANSWER, ensure_ascii=False))
    return directory


def fake_reply(executable, text):
    executable.with_suffix(".reply.json").write_text(text, encoding="utf-8")


class ReplyQueue(queue.Queue):
    def __init__(self):
        super().__init__()
        self.repeat = None

    def get_nowait(self):
        try:
            return super().get_nowait()
        except queue.Empty:
            if self.repeat is None:
                raise
            return self.repeat()


class LoopbackAI(FakeAI):
    def __init__(self, timeout):
        super().__init__(timeout)
        self.steps = ReplyQueue()

    def __enter__(self):
        super().__enter__()
        existing = self.server.RequestHandlerClass
        fixture = self

        class Handler(existing):
            def end_headers(self):
                try:
                    super().end_headers()
                except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                    # A cancelled WinHTTP request may close the socket before the held reply.
                    if self.command != "POST" or not any(
                        step.held and step.release.is_set() for step in fixture.active
                    ):
                        raise

            def do_GET(self):
                if (
                    self.path != "/v1/models"
                    or self.headers.get("Authorization") != f"Bearer {KEY}"
                ):
                    self.send_error(401)
                    return
                data = b'{"data":[{"id":"fixture-model"}]}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.server.RequestHandlerClass = Handler
        return self

    def make_user_root(self, root):
        user_root = root / "fake-user-root"
        (user_root / "data").mkdir(parents=True)
        settings = {
            "api_profiles": [profile(PROTOCOL, self.origin)],
            "selected_api_profile": "fixture",
            "chat_api_profile": "fixture",
            "automatic_summary": False,
        }
        (user_root / "data" / MEETING_SETTINGS).write_text(
            json.dumps(settings, ensure_ascii=False), "utf-8"
        )
        return user_root

    @contextmanager
    def reply(self, kind, text, *, held=False):
        try:
            with self.capture():
                if kind == "translation":
                    self.steps.repeat = lambda: self.translation_reply(text)
                    try:
                        yield
                    finally:
                        self.steps.repeat = None
                else:
                    reply = self.add(PROTOCOL, kind, text, held=held)
                    try:
                        yield
                    finally:
                        reply.release.set()
        except CheckError:
            raise CheckFailed("loopback_fixture_mismatch") from None

    def translation_reply(self, text):
        # File captions can submit an unfinished unit before the final unit.
        reply = Reply(PROTOCOL, "translation", text)
        self.active.append(reply)
        return reply
