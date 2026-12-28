"""Scripted Step 3 JSONL scenarios and their behavioral assertions."""

from dataclasses import dataclass
from functools import partial

from fake_http import ENDPOINTS, user_message
from fixtures import FAKE_TRANSCRIPT, configure, media, seed_chat, seed_meeting
from processes import KEY, CheckError, first_difference

DEFAULT = "chat_completions"
ANSWER = {"text": "交付在周五。", "citations": [0]}
TRUNCATED = {
    "chat_completions": {"choices": [{"finish_reason": "length"}]},
    "responses": {"status": "incomplete"},
    "anthropic": {"stop_reason": "max_tokens"},
}
TRUNCATION_ERROR = {
    "chat_completions": "总结输出达到长度限制，本次未更新进度，请缩短总结间隔后重试。",
    "responses": "总结输出不完整，本次未更新总结进度。",
    "anthropic": "总结输出不完整，本次未更新总结进度。",
}


@dataclass(frozen=True)
class Case:
    name: str
    run: object
    fixture: str = ""


def equal(expected, actual, label):
    if difference := first_difference(expected, actual, label):
        raise CheckError(difference)


def open_meeting(wire, directory):
    return wire.ask("meetings.open", directory=str(directory))["metadata"]["id"]


def chat_configure(wire, *, context=272000, effort="default"):
    wire.ask(
        "chat.configure", api_profile_id="fixture", context_tokens=context, reasoning_effort=effort
    )


def summary_cursor(wire):
    return wire.ask("snapshot")["meeting"]["metadata"]["summary_cursor"]


def wait_summary(wire, start, *, error=None):
    name = "summary.summary" if error is None else "summary.error"
    payload = wire.expect(name, start=start)
    if error is not None:
        equal(error, payload, "$summary.error")
    wire.expect("summary.busy", lambda value: value is False, start=start)
    return payload


def manual_summary(wire, ai, protocol, outcome="success"):
    from json import dumps

    directory = seed_meeting(wire.root, entries=2, saved=True)
    configure(wire, protocol, ai.origin)
    open_meeting(wire, directory)
    if outcome == "denied":
        reply = ai.add(protocol, "summary", f"upstream {KEY}", status=401, raw=True, held=True)
        error = "AI 服务：认证失败，请检查 API 密钥（HTTP 401）。"
    elif outcome == "truncated":
        reply = ai.add(protocol, "summary", dumps(TRUNCATED[protocol]), raw=True, held=True)
        error = TRUNCATION_ERROR[protocol]
    else:
        reply = ai.add(protocol, "summary", f" 核对&nbsp;完成 {KEY} ", held=True)
        error = None
    start = len(wire.frames)
    equal(True, wire.ask("summary.request"), "$summary.request")
    reply.allow(wire.backend.timeout)
    summary = wait_summary(wire, start, error=error)
    equal(1 if error else 2, summary_cursor(wire), "$summary_cursor")
    if error is None:
        equal("核对 完成 [redacted]", summary["text"], "$summary.text")
        equal(2, summary["first_entry"], "$summary.first_entry")
        equal(False, wire.ask("summary.request"), "$summary.request.after")


def file_start(wire, *, target=None, watch=True):
    source, model = media(wire.root)
    wire.ask("models.configure", selected_model="qwen-0.6b", model_file=str(model), device="cpu")
    if target:
        wire.ask(
            "captions.configure",
            enabled=True,
            display_mode="bilingual",
            target_language=target,
            api_profile_id="fixture",
        )
        if watch:
            wire.ask("captions.watch", enabled=True)
    start = len(wire.frames)
    wire.ask(
        "session.start",
        mode="file",
        title="合成录音",
        selection={"language": "zh"},
        file=str(source),
    )
    wire.expect("finished", start=start)
    snapshot = wire.ask("snapshot")
    entries = snapshot["meeting"]["entries"]
    equal([FAKE_TRANSCRIPT], [entry["text"] for entry in entries], "$file.transcript")
    return start


def summary_tail(wire, ai, protocol, automatic):
    configure(wire, protocol, ai.origin, automatic=automatic)
    if automatic:
        reply = ai.add(protocol, "summary", "尾段总结", held=True)
    start = file_start(wire)
    if automatic:
        reply.allow(wire.backend.timeout)
        equal("尾段总结", wait_summary(wire, start)["text"], "$tail.text")
    equal(1 if automatic else 0, summary_cursor(wire), "$tail.cursor")


def terminal(wire, start, submitted, status="completed"):
    meeting_id, request_id = submitted["meeting_id"], submitted["request_id"]

    def matches(update):
        return update["meeting_id"] == meeting_id and any(
            message["role"] == "assistant"
            and message["request_id"] == request_id
            and message["status"] == status
            for message in update["messages"]
        )

    update = wire.expect("chat.updated", matches, start=start)
    equal(
        ["meeting_id", "messages", "context", "activity", "activity_request_id"],
        list(update),
        "$chat.updated.keys",
    )
    return next(
        record
        for record in update["messages"]
        if record["role"] == "assistant" and record["request_id"] == request_id
    )


def send(wire, question="何时交付？"):
    start = len(wire.frames)
    return start, wire.ask("chat.send", question=question)


def direct(wire, ai, protocol):
    directory = seed_meeting(wire.root)
    configure(wire, protocol, ai.origin)
    open_meeting(wire, directory)
    chat_configure(wire, effort="none" if protocol == "anthropic" else "high")
    usage = wire.ask("chat.usage", question="何时交付？")
    equal(False, usage["retrieval_mode"], "$usage.retrieval_mode")
    reply = ai.add(protocol, "direct", ANSWER, held=True)
    start, sent = send(wire)
    reply.allow(wire.backend.timeout)
    equal(usage["estimated_tokens"], sent["estimated_tokens"], "$usage.estimated_tokens")
    result = terminal(wire, start, sent)
    equal("交付在周五。\n\n来源：[00:00:00–00:00:01]", result["text"], "$answer.text")
    equal(0, summary_cursor(wire), "$answer.summary_cursor")


def retrieval(wire, ai, route):
    import json

    directory = seed_meeting(wire.root, content="交付日期周五。" * 520)
    configure(wire, DEFAULT, ai.origin)
    open_meeting(wire, directory)
    chat_configure(wire, context=12288)
    equal(True, wire.ask("chat.usage", question="何时交付？")["retrieval_mode"], "$retrieval_mode")
    first = ai.add(
        DEFAULT, "route", {"mode": "global" if route == "global" else "targeted"}, held=True
    )
    if route in {"targeted", "invalid-citation"}:
        ai.add(DEFAULT, "research", {"action": "directory", "cursor": 0})
        ai.add(DEFAULT, "research", {"action": "search", "terms": ["周五"], "notes": "交付"})
        ai.add(DEFAULT, "research", {"action": "read", "cursor": 0})
        ai.add(DEFAULT, "research", {"action": "read", "cursor": 0, "notes": "重新核对"})
        answer = ANSWER if route == "targeted" else {**ANSWER, "citations": [99]}
        ai.add(DEFAULT, "research", {"action": "answer", **answer})
    else:
        if route == "scan":
            ai.add(DEFAULT, "research", {"action": "scan"})
        for _ in range(2):
            ai.add(DEFAULT, "extract", {"findings": []})
        ai.add(DEFAULT, "final", ANSWER)
    if route != "invalid-citation":
        ai.add(DEFAULT, "verify", ANSWER)
    start, sent = send(wire)
    first.allow(wire.backend.timeout)
    if route == "invalid-citation":
        answer = terminal(wire, start, sent, "failed")
        equal("回答包含未查阅或无效的来源，请重试", answer["error"], "$retrieval.error")
    else:
        answer = terminal(wire, start, sent)
        equal(True, answer["text"].startswith(ANSWER["text"]), "$retrieval.answer")
    if route in {"scan", "global"}:
        read_ids = []
        for _, body in ai.records:
            content = user_message(json.loads(body), DEFAULT)
            task = json.loads(content.rsplit("查阅任务（JSON）：\n", 1)[-1])
            if task["phase"] == "extract":
                read_ids.extend(item["id"] for item in task["source"]["items"])
        equal(list(range(7)), read_ids, "$extracted.chunks")


def cross_meeting(wire, ai):
    main = seed_meeting(wire.root)
    other = seed_meeting(wire.root, "other")
    configure(wire, DEFAULT, ai.origin)
    first = open_meeting(wire, main)
    chat_configure(wire)
    reply = ai.add(DEFAULT, "direct", ANSWER, held=True)
    start, sent = send(wire)
    if not reply.entered.wait(wire.backend.timeout):
        raise CheckError("跨会议问答尚未发起")
    second = open_meeting(wire, other)
    reply.allow(wire.backend.timeout)
    terminal(wire, start, sent)
    current = wire.ask("chat.list")
    equal(second, current["meeting_id"], "$visible.meeting_id")
    equal([], current["messages"], "$visible.messages")
    equal(first, open_meeting(wire, main), "$reopened.meeting_id")
    equal(sent["request_id"], wire.ask("chat.list")["messages"][-1]["request_id"], "$old.answer")


def cancel_http(wire, ai):
    directory = seed_meeting(wire.root)
    configure(wire, DEFAULT, ai.origin)
    open_meeting(wire, directory)
    chat_configure(wire)
    reply = ai.add(DEFAULT, "direct", ANSWER, held=True)
    start, sent = send(wire)
    if not reply.entered.wait(wire.backend.timeout):
        raise CheckError("待取消的 HTTP 问答尚未发起")
    equal(False, wire.ask("chat.cancel", request_id="another"), "$cancel.other")
    equal(True, wire.ask("chat.cancel", request_id=sent["request_id"]), "$cancel.match")
    equal("已停止等待，可重试", terminal(wire, start, sent, "cancelled")["error"], "$cancel.error")
    reply.allow(wire.backend.timeout)
    retry = ai.add(DEFAULT, "direct", ANSWER, held=True)
    start, sent = send(wire, "再核对一次？")
    retry.allow(wire.backend.timeout)
    terminal(wire, start, sent)
    equal(
        ["completed", "cancelled", "completed", "completed"],
        [message["status"] for message in wire.ask("chat.list")["messages"]],
        "$cancel.history",
    )


def compression(wire, ai, protocol, mode="completed"):
    directory = seed_meeting(wire.root)
    seed_chat(directory)
    configure(wire, protocol, ai.origin)
    meeting = open_meeting(wire, directory)
    chat_configure(wire)
    history = wire.ask("chat.list")["messages"]
    reply = ai.add(
        protocol,
        "compression",
        "周五交付",
        held=True,
        status=401 if mode == "failed" else 200,
    )
    start = len(wire.frames)
    job = wire.ask("chat.compress", meeting_id=meeting)
    wire.expect(
        "chat.updated",
        lambda p: p["context"]["status"] == "compressing",
        start=start,
    )
    if mode == "cancelled":
        if not reply.entered.wait(wire.backend.timeout):
            raise CheckError("待取消的压缩尚未发起")
        equal(True, wire.ask("chat.cancel", request_id=job["request_id"]), "$compression.cancel")
    reply.allow(wire.backend.timeout)
    context = wire.expect(
        "chat.updated",
        lambda p: p["context"]["status"] in {"completed", "failed", "cancelled"},
        start=start,
    )["context"]
    status = "completed" if mode in {"completed", "reset"} else mode
    equal(status, context["status"], "$compression.status")
    equal(2 if status == "completed" else 0, context["through_message"], "$compression.cursor")
    equal(2, context["revision"], "$compression.revision")
    equal(history, wire.ask("chat.list")["messages"], "$compression.history")
    equal(0, summary_cursor(wire), "$compression.summary_cursor")
    if mode == "reset":
        context = wire.ask("chat.context.reset", meeting_id=meeting)
        equal(
            ("idle", 0, "", "", 3),
            (
                context["status"],
                context["through_message"],
                context["summary"],
                context["request_id"],
                context["revision"],
            ),
            "$compression.reset",
        )
        equal(history, wire.ask("chat.list")["messages"], "$reset.history")


def translation(wire, ai, protocol, mode="ready"):
    configure(wire, protocol, ai.origin)
    if mode != "same":
        reply = ai.add(
            protocol,
            "translation",
            "Synthetic transcript.",
            held=True,
            status=401 if mode == "error" else 200,
        )
    start = file_start(wire, target="zh" if mode == "same" else "en", watch=mode != "same")
    if mode == "same":
        wire.ask("captions.watch", enabled=True)
    wire.expect("translation.units", lambda p: bool(p["units"]), start=start)
    if mode != "same":
        reply.allow(wire.backend.timeout)
    result = wire.expect("translation", start=start)
    equal(FAKE_TRANSCRIPT, result["source_text"], "$translation.source")
    equal("error" if mode == "error" else "ready", result["state"], "$translation.state")
    if mode != "error":
        equal(
            FAKE_TRANSCRIPT if mode == "same" else "Synthetic transcript.",
            result["text"],
            "$translation.text",
        )
    elif "HTTP 401" not in (result["error"] or ""):
        raise CheckError("翻译失败缺少安全的 HTTP 状态")
    wire.ask("captions.watch", enabled=False)
    wire.ask("captions.configure", enabled=False, display_mode="original", target_language="en")
    equal([], wire.ask("snapshot")["translations"], "$translation.reset")


def note_crud(wire, _ai):
    equal([], wire.ask("notes.groups"), "$notes.empty")
    group = wire.ask("notes.group.create", title="  行动项  ")
    equal("行动项", group["title"], "$group.title")
    group = wire.ask("notes.group.rename", group_id=group["id"], title="交付")
    created = wire.ask("notes.create", group_id=group["id"])
    wire.ask("notes.create", group_id=group["id"], title="第二条", content="原文")
    changed = wire.ask(
        "notes.update", note_id=created["id"], title="核对", content="新正文\n第二行"
    )
    equal(2, wire.ask("notes.groups")[0]["note_count"], "$group.note_count")
    equal(changed, wire.ask("notes.list", group_id=group["id"])[0], "$notes.order")
    wire.ask("notes.delete", note_id=created["id"])
    equal(1, len(wire.ask("notes.list", group_id=group["id"])), "$notes.delete")
    wire.ask("notes.group.delete", group_id=group["id"])
    equal([], wire.ask("notes.groups"), "$group.delete")


def note_extract(wire, _ai):
    main = seed_meeting(wire.root)
    seed_chat(main)
    other = seed_meeting(wire.root, "other")
    meeting = open_meeting(wire, main)
    open_meeting(wire, other)
    wire.ask("notes.from_chat", "该回答尚未完成或不存在", meeting_id=meeting, request_id="missing")
    group = wire.ask("notes.meeting_group", meeting_id=meeting)
    equal(group, wire.ask("notes.meeting_group", meeting_id=meeting), "$notes.group.reused")
    note = wire.ask("notes.from_chat", meeting_id=meeting, request_id="seed-question-0")
    equal(group["id"], note["group_id"], "$notes.source.group")
    changed = wire.ask("notes.update", note_id=note["id"], title="人工整理", content="保留我的修改")
    equal(
        changed,
        wire.ask("notes.from_chat", meeting_id=meeting, request_id="seed-question-0"),
        "$notes.idempotent",
    )
    wire.ask("meetings.delete", directory=str(main))
    equal(False, main.exists(), "$meetings.deleted")
    equal([changed], wire.ask("notes.list", group_id=group["id"]), "$notes.retained")


def agent_discovery(wire, _ai, connection):
    equal("0.1.0", wire.ask("profiles.agent_version", connection=connection), "$agent.version")
    only = wire.ask("profiles.agent_catalog", connection=connection, include_models=False)
    catalog = wire.ask("profiles.agent_catalog", connection=connection)
    equal([], only["models"], "$agent.current_only")
    equal(only["default_model"], catalog["default_model"], "$agent.default")
    expected_default = "configured" if connection == "codex" else "my-current"
    equal(expected_default, catalog["default_model"], "$agent.model")
    expected = ["recommended", "configured"] if connection == "codex" else ["my-current", "another"]
    equal(expected, [item["id"] for item in catalog["models"]], "$agent.models")
    equal(str(wire.agents / f"{connection}.exe"), catalog["executable"], "$agent.executable")
    equal("", catalog["warning"], "$agent.warning")


def agent_chat(wire, ai, connection, cancel=False):
    directory = seed_meeting(wire.root)
    configure(wire, DEFAULT, ai.origin, connection=connection)
    open_meeting(wire, directory)
    chat_configure(wire)
    start, sent = send(wire)
    if cancel:
        wire.children.wait_agent(wire.backend.timeout)
        equal(True, wire.ask("chat.cancel", request_id=sent["request_id"]), "$agent.cancel")
        terminal(wire, start, sent, "cancelled")
        wire.children.wait_agent(min(3, wire.backend.timeout), running=False)
    else:
        # The published fixture streams plain text and its completed frame lacks
        # MeetingAgent's JSON answer envelope. Exercise the framed rejection.
        wire.stderr_markers.append(
            f"agent first text provider={connection} request={sent['request_id']}".encode()
        )
        status = terminal(wire, start, sent, "failed")
        equal(
            "问答模型未按查阅格式返回结果，请重试或切换模型",
            status["error"],
            "$agent.stream.error",
        )


def agent_redaction(wire, ai):
    directory = seed_meeting(wire.root)
    for connection, label in (("codex", "Codex"), ("agy", "Antigravity (agy)")):
        configure(wire, DEFAULT, ai.origin, connection=connection)
        open_meeting(wire, directory)
        chat_configure(wire)
        start, sent = send(wire)
        answer = terminal(wire, start, sent, "failed")
        equal(f"请先在 {label} 命令行中登录，再重试", answer["error"], "$agent.auth")


def background(wire, ai, reopen):
    main = seed_meeting(wire.root)
    other = seed_meeting(wire.root, "other")
    configure(wire, DEFAULT, ai.origin)
    meeting = open_meeting(wire, main)
    reply = ai.add(DEFAULT, "summary", "后台保存", held=True)
    start = len(wire.frames)
    equal(True, wire.ask("summary.request"), "$background.request")
    wire.expect("summary.busy", lambda value: value is True, start=start)
    if not reply.entered.wait(wire.backend.timeout):
        raise CheckError("待退场的总结尚未发起")
    switch = len(wire.frames)
    open_meeting(wire, other)
    wire.expect("summary.busy", lambda value: value is False, start=switch)
    wire.ask("meetings.delete", "该会议正在总结，请等总结完成后再删除", directory=str(main))
    if reopen:
        opened = len(wire.frames)
        equal(meeting, open_meeting(wire, main), "$background.reopen")
        wire.expect("summary.busy", lambda value: value is True, start=opened)
        reply.allow(wire.backend.timeout)
        wait_summary(wire, opened)
        equal(1, summary_cursor(wire), "$background.cursor")
    else:
        # Keep the other meeting visible while the original worker saves.
        reply.allow(wire.backend.timeout)
        from contextlib import closing
        from time import monotonic, sleep

        from livecaptions_meetings import MeetingStore

        deadline = monotonic() + wire.backend.timeout
        with closing(MeetingStore(main)) as store:
            while store.metadata["summary_cursor"] != 1:
                if monotonic() >= deadline:
                    raise CheckError("后台排空未写入原会议")
                sleep(0.02)
        equal(0, summary_cursor(wire), "$other.summary_cursor")
        open_meeting(wire, main)
        equal(1, summary_cursor(wire), "$reloaded.summary_cursor")


def errors(wire, ai):
    equal(False, wire.ask("summary.request"), "$summary.no_meeting")
    equal({"meeting_id": None, "messages": []}, wire.ask("chat.list"), "$chat.no_meeting")
    wire.ask("chat.send", "请先打开或开始会议", question="问题")
    wire.ask("chat.context.reset", "当前会议已切换，请重新打开上下文设置", meeting_id="stale")
    wire.ask("notes.group.create", "名称须为非空单行文字", title="多\n行")
    wire.ask("notes.create", "笔记分组不存在", group_id="missing")
    wire.ask("profiles.agent_version", "不支持的本地 Agent", connection="unknown")
    wire.ask("schedule.set", "总结间隔须为整数分钟", minutes=True, automatic=False)
    configure(wire, DEFAULT, ai.origin)
    directory = seed_meeting(wire.root)
    open_meeting(wire, directory)
    wire.ask("chat.send", "请输入问题", question="　 ")
    wire.ask("chat.send", "'NoneType' object has no attribute 'strip'", question=None)


CASES = [
    *(
        Case(
            f"summary-{outcome}-{protocol}",
            partial(manual_summary, protocol=protocol, outcome=outcome),
        )
        for protocol in ENDPOINTS
        for outcome in ("manual", "denied", "truncated")
    ),
    *(
        Case(
            f"summary-{name}-{protocol}",
            partial(summary_tail, protocol=protocol, automatic=automatic),
            "native",
        )
        for protocol in ENDPOINTS
        for name, automatic in (("automatic-tail", True), ("manual-tail", False))
        if automatic or protocol == DEFAULT
    ),
    *(
        Case(f"chat-direct-{protocol}", partial(direct, protocol=protocol))
        for protocol in ENDPOINTS
    ),
    *(
        Case(f"chat-{route}", partial(retrieval, route=route))
        for route in ("targeted", "global", "scan", "invalid-citation")
    ),
    Case("chat-cross-meeting", cross_meeting),
    Case("chat-cancel-http", cancel_http),
    *(
        Case(f"compress-{protocol}", partial(compression, protocol=protocol))
        for protocol in ENDPOINTS
    ),
    *(
        Case(f"compress-{mode}", partial(compression, protocol=DEFAULT, mode=mode))
        for mode in ("reset", "failed", "cancelled")
    ),
    *(
        Case(f"translation-{protocol}", partial(translation, protocol=protocol), "native")
        for protocol in ENDPOINTS
    ),
    *(
        Case(f"translation-{mode}", partial(translation, protocol=DEFAULT, mode=mode), "native")
        for mode in ("same", "error")
    ),
    Case("notes-crud", note_crud),
    Case("notes-extract-delete-meeting", note_extract),
    *(
        Case(f"agent-{name}-discovery", partial(agent_discovery, connection=name))
        for name in ("codex", "agy")
    ),
    *(
        Case(f"agent-{name}-stream", partial(agent_chat, connection=name))
        for name in ("codex", "agy")
    ),
    *(
        Case(
            f"agent-{name}-cancel",
            partial(agent_chat, connection=name, cancel=True),
            "--fixture-hang",
        )
        for name in ("codex", "agy")
    ),
    Case("agent-stderr-redaction", agent_redaction, "--fixture-nonzero"),
    Case("summary-background-drain", partial(background, reopen=False)),
    Case("summary-background-reopen", partial(background, reopen=True)),
    Case("errors", errors),
]
