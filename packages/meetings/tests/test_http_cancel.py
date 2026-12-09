import socket
import threading
import time

from livecaptions_meetings.chat_context import request_chat
from livecaptions_meetings.client import HttpSummaryClient, SummarySettings


def silent_provider(server, received, closed):
    """Accept one request and never answer, like a provider still generating."""
    connection, _ = server.accept()
    with connection:
        connection.settimeout(5)
        data = b""
        while b"\r\n\r\n" not in data:
            data += connection.recv(65536)
        received.set()
        while True:
            try:
                chunk = connection.recv(65536)
            except TimeoutError:
                return
            except OSError:
                break
            if not chunk:
                break
        closed.set()


def test_cancel_closes_a_request_still_waiting_for_the_provider():
    server = socket.create_server(("127.0.0.1", 0))
    received, closed, cancelled = threading.Event(), threading.Event(), threading.Event()
    threading.Thread(target=silent_provider, args=(server, received, closed), daemon=True).start()
    port = server.getsockname()[1]
    client = HttpSummaryClient(
        SummarySettings(f"http://127.0.0.1:{port}/v1", "model", "key", timeout_seconds=30)
    )
    outcome = []

    def ask():
        try:
            request_chat(client, [{"role": "user", "content": "问题"}], cancelled)
        except BaseException as exc:  # noqa: BLE001 - the test inspects the raised type
            outcome.append(exc)

    worker = threading.Thread(target=ask)
    worker.start()
    try:
        assert received.wait(3)
        started = time.monotonic()
        cancelled.set()
        worker.join(3)
        assert not worker.is_alive()
        assert isinstance(outcome[0], InterruptedError)
        assert closed.wait(3), "the provider connection stayed open after cancel"
        assert time.monotonic() - started < 2
    finally:
        cancelled.set()
        server.close()


def slow_body_provider(server, headers_sent, closed):
    """Send the response headers and part of the body, then stall like a slow gateway."""
    connection, _ = server.accept()
    with connection:
        connection.settimeout(5)
        data = b""
        while b"\r\n\r\n" not in data:
            data += connection.recv(65536)
        connection.sendall(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{"
        )
        headers_sent.set()
        while True:
            try:
                chunk = connection.recv(65536)
            except TimeoutError:
                return
            except OSError:
                break
            if not chunk:
                break
        closed.set()


def test_cancel_closes_a_request_while_reading_the_body():
    server = socket.create_server(("127.0.0.1", 0))
    headers_sent, closed, cancelled = threading.Event(), threading.Event(), threading.Event()
    threading.Thread(
        target=slow_body_provider, args=(server, headers_sent, closed), daemon=True
    ).start()
    port = server.getsockname()[1]
    client = HttpSummaryClient(
        SummarySettings(f"http://127.0.0.1:{port}/v1", "model", "key", timeout_seconds=30)
    )
    outcome = []

    def ask():
        try:
            client.chat_cancellable([{"role": "user", "content": "问题"}], cancelled)
        except BaseException as exc:  # noqa: BLE001 - the test inspects the raised type
            outcome.append(exc)

    worker = threading.Thread(target=ask)
    worker.start()
    try:
        assert headers_sent.wait(3)
        time.sleep(0.2)  # let the client start reading the body
        started = time.monotonic()
        cancelled.set()
        worker.join(3)
        assert not worker.is_alive()
        assert isinstance(outcome[0], InterruptedError)
        assert closed.wait(3), "the body read kept the provider connection open"
        assert time.monotonic() - started < 2
    finally:
        cancelled.set()
        server.close()


def test_request_cancelled_before_sending_never_connects():
    cancelled = threading.Event()
    cancelled.set()
    client = HttpSummaryClient(
        SummarySettings("http://127.0.0.1:9/v1", "model", "key", timeout_seconds=30)
    )
    try:
        client.chat_cancellable([{"role": "user", "content": "问题"}], cancelled)
    except InterruptedError:
        return
    raise AssertionError("a cancelled request was sent")
