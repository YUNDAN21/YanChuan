"""Build reports without persisting backend configuration or raw diagnostics."""

import json
import re
from dataclasses import dataclass, field
from ipaddress import ip_address
from pathlib import Path
from time import perf_counter
from urllib.parse import unquote, unquote_plus, urlsplit

PRIVATE_KEY = re.compile(r"api_key|authorization|token|secret|password", re.IGNORECASE)
PRIVATE_URL_PARAM = re.compile(r"key|token|secret|sig|auth|password", re.IGNORECASE)
REDACTED = "<redacted>"


class CheckFailed(Exception):
    def __init__(self, code, *, text="", **details):
        super().__init__(code)
        self.code = code
        self.text = text
        self.details = details


@dataclass
class Redactor:
    literals: set[str] = field(default_factory=set)
    hosts: set[str] = field(default_factory=set)

    def collect(self, value):
        if isinstance(value, dict):
            for name, item in value.items():
                if isinstance(item, str) and item:
                    if PRIVATE_KEY.search(name) or name in {"base_url", "model", "chat_model"}:
                        self.literals.add(item)
                        if item.strip():
                            self.literals.add(item.strip())
                    if name == "base_url":
                        self.collect_url(item)
                self.collect(item)
        elif isinstance(value, list):
            for item in value:
                self.collect(item)

    def collect_url(self, value):
        normalized = value.strip()
        if not normalized:
            return
        if "://" not in normalized:
            normalized = "https://" + normalized.removeprefix("//")
        try:
            url = urlsplit(normalized)
        except ValueError:
            # The complete value is protected even when it cannot be parsed as a URL.
            return
        self.literals.add(url._replace(path=url.path.rstrip("/")).geturl())
        host = url.hostname
        if host:
            canonical = host.rstrip(".")
            loopback = canonical == "localhost"
            try:
                loopback = ip_address(canonical).is_loopback
            except ValueError:
                pass
            if canonical and not loopback:
                self.hosts.add(canonical)
        userinfo, separator, _ = url.netloc.rpartition("@")
        if separator:
            for credential in filter(None, userinfo.split(":", 1)):
                self.literals.update((credential, unquote(credential)))
        for component in (url.query, url.fragment):
            for pair in component.split("&"):
                name, separator, raw = pair.partition("=")
                if not separator:
                    continue
                decoded = unquote_plus(raw)
                if raw and (PRIVATE_URL_PARAM.search(unquote_plus(name)) or len(decoded) >= 12):
                    self.literals.update((raw, decoded))
        if "=" not in url.fragment and len(unquote(url.fragment)) >= 12:
            self.literals.update((url.fragment, unquote(url.fragment)))

    def text(self, value):
        patterns = [(item, re.escape(item)) for item in self.literals]
        patterns.extend((host, rf"(?i:{re.escape(host)})") for host in self.hosts)
        if not patterns:
            return value
        pattern = "|".join(regex for _, regex in sorted(patterns, key=lambda row: -len(row[0])))
        return re.sub(pattern, lambda _: REDACTED, value)

    def clean(self, value):
        if isinstance(value, str):
            return self.text(value)
        if isinstance(value, list):
            return [self.clean(item) for item in value]
        if isinstance(value, dict):
            return {
                self.text(name): REDACTED if PRIVATE_KEY.search(name) else self.clean(item)
                for name, item in value.items()
            }
        return value


@dataclass
class Report:
    fake: bool
    redactor: Redactor = field(default_factory=Redactor)
    checks: dict = field(default_factory=dict)

    def record(self, name, status, *, elapsed=0, text="", code=None, **details):
        self.checks[name] = {
            "status": status,
            "elapsed_ms": round(elapsed * 1000, 3),
            "answer_length": len(text),
            "answer_excerpt": self.redactor.text(text)[:80],
            "error_code": code,
            **details,
        }

    def run(self, name, check):
        started = perf_counter()
        try:
            details = check() or {}
        except CheckFailed as exc:
            self.record(
                name,
                "fail",
                elapsed=perf_counter() - started,
                text=exc.text,
                code=exc.code,
                **exc.details,
            )
            return False
        except (OSError, ValueError, KeyError, TypeError) as exc:
            self.record(name, "fail", elapsed=perf_counter() - started, code=type(exc).__name__)
            return False
        self.record(name, "pass", elapsed=perf_counter() - started, **details)
        return True

    def write(self, root: Path):
        passed = all(row["status"] != "fail" for row in self.checks.values())
        report = {"mode": "fake" if self.fake else "live", "passed": passed, "checks": self.checks}
        (root / "report.json").write_text(
            json.dumps(self.redactor.clean(report), ensure_ascii=False, indent=2) + "\n", "utf-8"
        )
        lines = ["# Rust 后台 AI 抽检", "", f"模式：{report['mode']}", ""]
        for name, row in self.checks.items():
            lines += [f"## {name}", ""]
            for field_name, value in row.items():
                if value is not None:
                    lines.append(
                        f"- {field_name}：{json.dumps(self.redactor.clean(value), ensure_ascii=False)}"
                    )
            lines.append("")
        (root / "report.md").write_text(self.redactor.text("\n".join(lines)), "utf-8")
        return int(not passed)
