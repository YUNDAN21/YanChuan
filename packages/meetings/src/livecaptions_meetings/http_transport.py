"""Shared HTTP identity and safe diagnostics for AI providers."""

import http.client
import socket
from urllib.error import HTTPError
from urllib.request import HTTPHandler, HTTPRedirectHandler, HTTPSHandler, build_opener

from .errors import SummaryError

# The desktop app release this backend ships with; tests/release keeps it equal to the
# <Version> of apps/desktop-winui/LiveCaptions.csproj.
APPLICATION_VERSION = "0.3.0"
USER_AGENT = f"YanChuan/{APPLICATION_VERSION}"


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class ConnectionTracker:
    """Remembers a request's connection so another thread can abort it while it blocks."""

    def __init__(self):
        self.connection = None
        self.sock = None

    def wrap(self, connection_class):
        def create(host, **arguments):
            self.connection = connection_class(host, **arguments)
            self.connection.tracker = self
            return self.connection

        return create

    def abort(self):
        # Shutting the socket down wakes a blocked connect, header wait or body read.
        # urllib clears ``connection.sock`` once headers arrive, so the socket recorded at
        # connect time is what the response body is still being read from.
        for sock in (self.sock, getattr(self.connection, "sock", None)):
            if sock is not None:
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass


class _TrackedHTTPConnection(http.client.HTTPConnection):
    tracker = None

    def connect(self):
        super().connect()
        if self.tracker is not None:
            self.tracker.sock = self.sock


class _TrackedHTTPSConnection(http.client.HTTPSConnection):
    tracker = None

    def connect(self):
        super().connect()
        if self.tracker is not None:
            self.tracker.sock = self.sock


class _TrackedHTTPHandler(HTTPHandler):
    def __init__(self, tracker):
        super().__init__()
        self.tracker = tracker

    def http_open(self, req):
        return self.do_open(self.tracker.wrap(_TrackedHTTPConnection), req)


class _TrackedHTTPSHandler(HTTPSHandler):
    def __init__(self, tracker):
        super().__init__()
        self.tracker = tracker

    def https_open(self, req):
        return self.do_open(self.tracker.wrap(_TrackedHTTPSConnection), req, context=self._context)


def provider_opener(tracker=None):
    """Provider credentials stay on the configured endpoint, including on redirects."""
    if tracker is None:
        return build_opener(_NoRedirect())
    return build_opener(_NoRedirect(), _TrackedHTTPHandler(tracker), _TrackedHTTPSHandler(tracker))


class ProviderHttpError(SummaryError):
    """Safe HTTP diagnostic; retains only status and a locally generated message."""

    def __init__(self, error: HTTPError):
        super().__init__(http_error_message(error, "AI 服务"))


def request_headers(authentication: dict[str, str], *, json_body=False) -> dict[str, str]:
    headers = {"User-Agent": USER_AGENT, "Accept": "application/json", **authentication}
    if json_body:
        headers["Content-Type"] = "application/json"
    return headers


def http_error_message(error: HTTPError, operation: str) -> str:
    """Classify responses without displaying provider bodies or credentials."""
    content_type = error.headers.get("Content-Type", "").lower() if error.headers else ""
    challenge = error.headers.get("cf-mitigated", "") if error.headers else ""
    if error.code == 403 and ("text/html" in content_type or challenge == "challenge"):
        detail = "请求被网关或防护页面拦截，请检查服务端访问规则"
    elif error.code == 401:
        detail = "认证失败，请检查 API 密钥"
    elif error.code == 403:
        detail = "访问被拒绝，请检查 API 密钥权限及服务端访问规则"
    elif error.code in {404, 405} and operation == "获取模型列表":
        detail = "该 API 未提供模型列表接口，可手动填写模型"
    else:
        detail = "服务请求失败"
    return f"{operation}：{detail}（HTTP {error.code}）。"
