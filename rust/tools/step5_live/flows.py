"""Exercise the backend protocol and judge the corresponding events."""

from collections import Counter
from dataclasses import dataclass
from time import perf_counter, sleep
from urllib.parse import urlsplit

from reporting import CheckFailed
from settings import lookup_http
from wire import TIMEOUT, resource_counts

QUESTION = "这场会议主要讲了什么？用一句话回答。"
HTTP_DELAYS = (50, 150, 400, 1000)
TERMINAL = {"completed", "failed", "cancelled", "interrupted"}


def transcribe(wire, audio):
    start = len(wire.frames)
    session = wire.ask(
        "session.start",
        mode="file",
        title="AI 接口抽检",
        file=str(audio),
        selection={"language": "zh"},
    )["session_id"]

    def in_session(frame):
        return frame.get("type") == "event" and frame.get("session_id") == session

    wire.event({"finished"}, start=start, match=in_session)
    events = [item.data for item in wire.frames[start:] if item.data.get("session_id") == session]
    if not any(
        event.get("name") == "state" and event["payload"]["state"] == "ended" for event in events
    ):
        raise CheckFailed("file_session_failed")
    if not any(
        event.get("name") == "transcript" and event["payload"]["text"].strip() for event in events
    ):
        raise CheckFailed("empty_transcript")
    return start, session


def summary(wire):
    start = len(wire.frames)
    if wire.ask("summary.request") is not True:
        raise CheckFailed("summary_not_started")
    result = wire.event({"summary.summary", "summary.error"}, start=start).data
    if result["name"] == "summary.error":
        raise CheckFailed("summary_error")
    text = result["payload"]["text"]
    if not text.strip():
        raise CheckFailed("empty_summary")
    return {"text": text}


@dataclass(frozen=True)
class Chat:
    start: int
    sent: float
    meeting_id: str
    request_id: str

    @classmethod
    def send(cls, wire):
        start = len(wire.frames)
        id_, sent = wire.send("chat.send", question=QUESTION)
        job = wire.result(id_, start=start, deadline=sent + TIMEOUT)
        return cls(start, sent, job["meeting_id"], job["request_id"])

    def message(self, frame):
        if frame.get("name") != "chat.updated":
            return None
        update = frame["payload"]
        if update["meeting_id"] != self.meeting_id:
            return None
        return next(
            (
                item
                for item in update["messages"]
                if item["request_id"] == self.request_id
                and item["role"] == "assistant"
                and item["status"] in TERMINAL
            ),
            None,
        )

    def terminal(self, wire, deadline):
        frame = wire.wait(self.message, start=self.start, deadline=deadline)
        return frame.at, self.message(frame.data)


def answer(wire, redact):
    chat = Chat.send(wire)
    _, message = chat.terminal(wire, chat.sent + TIMEOUT)
    if message["status"] != "completed" or not message["text"].strip():
        raise CheckFailed(
            "chat_" + message["status"],
            terminal_state=message["status"],
            error=redact(message.get("error") or "")[:200],
        )
    return {"text": message["text"], "terminal_state": message["status"]}


def cancellation_ok(state, observed, sent, limit, *, allow_completed, cancel_accepted):
    if state == "completed":
        return allow_completed and (observed <= sent or cancel_accepted is False)
    return state == "cancelled" and 0 <= observed - sent < limit


def cancel(wire, delay, limit, *, allow_completed):
    chat = Chat.send(wire)
    while (remaining := chat.sent + delay - perf_counter()) > 0:
        sleep(remaining)
    cancel_id, sent = wire.send("chat.cancel", request_id=chat.request_id)
    details = {
        "requested_delay_ms": round(delay * 1000),
        "actual_delay_ms": round((sent - chat.sent) * 1000, 3),
        "cancel_to_terminal_ms": None,
        "terminal_state": None,
    }
    # Collect late terminal events for diagnosis. Acceptance still uses the exact limit.
    deadline = sent + limit + 3
    try:
        observed, message = chat.terminal(wire, deadline)
        state = message["status"]
        details.update(
            terminal_state=state,
            cancel_to_terminal_ms=round(max(0, observed - sent) * 1000, 3),
        )
        accepted = wire.result(cancel_id, start=chat.start, deadline=deadline)
        details["cancel_accepted"] = accepted
    except CheckFailed as exc:
        raise CheckFailed(exc.code, **details) from None
    if not cancellation_ok(
        state, observed, sent, limit, allow_completed=allow_completed, cancel_accepted=accepted
    ) or (state == "cancelled" and accepted is not True):
        raise CheckFailed("cancellation_criterion_failed", **details)
    return {"text": message["text"], **details}


def agent_cancel(wire, children):
    baseline = set(children.scan())
    result = {}
    problem = None
    try:
        result = cancel(wire, 2, 2, allow_completed=False)
    except CheckFailed as exc:
        problem = exc
    deadline = perf_counter() + 3.5
    while True:
        states = children.scan()
        observed = {
            identity: ended for identity, ended in states.items() if identity not in baseline
        }
        remaining = sum(ended is None for ended in observed.values())
        if not remaining or perf_counter() >= deadline:
            break
        sleep(0.025)
    with children.lock:
        agy_observed = any(children.owned[item].name == "agy.exe" for item in observed)
        process_check = {
            "agy_observed": agy_observed,
            "observed_processes": len(observed),
            "remaining_processes": remaining,
            "werfault_observed": any("Windows 错误报告进程" in error for error in children.errors),
        }
        clean = not children.errors
    if problem is not None:
        raise CheckFailed(problem.code, **problem.details, **process_check)
    if not agy_observed or remaining or not clean:
        text = result.pop("text")
        raise CheckFailed("agent_process_tree_check_failed", text=text, **result, **process_check)
    return {**result, **process_check}


def require_selected(configuration, selection, role):
    profile = selection.require_http(role)
    selected = configuration["selected_api_profile"]
    if role == "chat":
        selected = configuration.get("chat_api_profile") or selected
    if selected != profile.id:
        raise CheckFailed(f"backend_{role}_selection_mismatch")
    return lookup_http(configuration, profile)


def models(wire, configuration, selection):
    profile = require_selected(configuration, selection, "summary")
    found = wire.ask(
        "profiles.models",
        base_url=profile["base_url"],
        api_key=profile["api_key"],
        protocol=profile["protocol"],
    )
    if not isinstance(found, list):
        raise CheckFailed("invalid_models_response")
    return {"model_count": len(found)}


def translation_status(wire, start, session, redact):
    counts = Counter(ready=0, error=0, skipped=0)
    excerpts = []
    errors = []
    results = set()
    expected = {}
    first_text = ""
    index = start
    deadline = perf_counter() + TIMEOUT

    def matches(frame):
        return frame.get("type") == "event" and frame.get("session_id") == session

    def consume():
        nonlocal index, first_text
        for frame in wire.frames[index:]:
            event = frame.data
            if not matches(event):
                continue
            if event.get("name") == "translation.units":
                expected.update(
                    (unit["key"], unit["text"])
                    for unit in event["payload"]["units"]
                    if not unit["pending"]
                )
            if event.get("name") == "translation":
                item = event["payload"]
                if not item["pending"]:
                    results.add((item["key"], item["source_text"]))
                counts[item["state"]] += 1
                if item["state"] == "error" and len(errors) < 3:
                    errors.append(redact(item.get("error") or "")[:160])
                if item["state"] == "ready" and len(excerpts) < 3:
                    if not excerpts:
                        first_text = item["text"]
                    excerpts.append(redact(item["text"])[:80])
        index = len(wire.frames)

    problem = None
    try:
        consume()
        while set(expected.items()) - results:
            wire.event({"translation"}, start=index, match=matches, deadline=deadline)
            consume()
    except CheckFailed as exc:
        problem = exc.code
    data = {
        "counts": dict(counts),
        "translations": excerpts,
        "unresolved_units": len(set(expected.items()) - results),
        "errors": errors,
    }
    if problem or counts["error"] or not counts["ready"]:
        raise CheckFailed(problem or "translation_incomplete", text=first_text, **data)
    return {"text": first_text, **data}


def translate(wire, audio, configuration, selection, redact):
    profile = selection.require_http("translation")
    lookup_http(configuration, profile)
    wire.ask(
        "captions.configure",
        enabled=True,
        display_mode="bilingual",
        target_language="en",
        api_profile_id=profile.id,
    )
    if wire.ask("captions.watch", enabled=True) is not True:
        raise CheckFailed("caption_watch_failed")
    start, session = transcribe(wire, audio)
    return translation_status(wire, start, session, redact)


def require_tls(configuration, selection, fake):
    profile = require_selected(configuration, selection, "chat")
    if not fake and urlsplit(profile["base_url"]).scheme != "https":
        raise CheckFailed("https_chat_profile_required")


def resources(wire):
    return resource_counts(wire.proc.pid)
