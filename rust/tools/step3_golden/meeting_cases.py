"""Generate meeting and desktop-service expectations through the Python entry points."""

import json
from contextlib import closing
from dataclasses import asdict
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event
from types import SimpleNamespace
from unittest.mock import patch

from fixture import MEETINGS, SERVICE, json_fixture, wire_json
from livecaptions_meetings import chat, chat_context, client, meeting_agent, prompts
from livecaptions_meetings.agent_catalog import _model_id
from livecaptions_meetings.answer_preview import answer_preview
from livecaptions_meetings.meeting_reference import MeetingReference
from livecaptions_meetings.protocols import PROTOCOL_LABELS, wire_protocol
from livecaptions_meetings.store import MeetingStore, TranscriptEntry
from livecaptions_service import translation
from livecaptions_service.notes import NotesService

TITLE = "离线会议“原型”👩‍💻"
MEETING_ID = "meeting-fixture"
TEXT = "中文🫨e\u0301👩‍💻"
ENTRIES = [
    TranscriptEntry(1, "seg-1", 0.0, 9.25, "预算是 42 份。ＡＢＣ " + TEXT),
    TranscriptEntry(2, "seg-2", 9.25, 20.0, "决定周五交付，Cafe\u0301。"),
]
BASE_URL = "https://fixture.invalid/gateway/v1"
FAKE_KEY = "sk-test-fake-01"
MODEL = "fixture-model"
EFFORTS = ("default", "none", "low", "medium", "high", "xhigh", "max")
REASONING_KEYS = {"reasoning_effort", "reasoning", "thinking", "output_config"}
CHAT_RESULT = "这是一条离线结果 🫨。"
QUESTION = "交付时间是什么？👩‍💻"
REFERENCE_TEXT = '转写：预算 42 份。\n总结："周五交付"。'

HISTORY = [
    chat.ChatMessage(1, "r1", "user", "预算多少？", "completed", "", MODEL, "", 2),
    chat.ChatMessage(2, "r1", "assistant", "预算是 42 份。", "completed", "", MODEL, "", 2),
    chat.ChatMessage(3, "r2", "user", "需要确认什么？", "completed", "", MODEL, "", 2),
    chat.ChatMessage(4, "r2", "assistant", "确认交付时间。", "completed", "", MODEL, "", 2),
    chat.ChatMessage(5, "r3", "user", "无效轮次", "completed", "", MODEL, "", 2),
    chat.ChatMessage(6, "r3", "assistant", "", "failed", "离线失败", MODEL, "", 2),
]

HTTP_PARAMETERS = {"base_url": BASE_URL, "model": MODEL, "api_key": FAKE_KEY}
BODY_SOURCES = tuple(type(wire_protocol(name)).body for name in PROTOCOL_LABELS)
CONVERSATION_SOURCES = tuple(
    type(wire_protocol(name)).conversation_body for name in PROTOCOL_LABELS
)


class RecordingOpener:
    """Capture the real urllib Request with a deterministic in-memory response."""

    def __init__(self, protocol):
        self.protocol = protocol
        self.requests = []

    def open(self, request, timeout):
        payloads = {
            "chat_completions": {"choices": [{"message": {"content": CHAT_RESULT}}]},
            "responses": {
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": CHAT_RESULT}],
                    }
                ],
            },
            "anthropic": {
                "type": "message",
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": CHAT_RESULT}],
            },
        }
        self.requests.append(
            {
                "url": request.full_url,
                "timeout_seconds": timeout,
                "body_json": request.data.decode("utf-8"),
            }
        )
        return BytesIO(wire_json(payloads[self.protocol]).encode())


def offline_client(settings):
    transport = client.create_summary_client(settings)
    transport._opener = RecordingOpener(settings.protocol)
    return transport


class ScriptedChat:
    def __init__(self, replies):
        self.replies = iter(replies)
        self.requests = []

    def chat(self, messages):
        self.requests.append(messages)
        return next(self.replies)


def summary_cases():
    entries = [asdict(entry) for entry in ENTRIES]
    cases = []
    for size in (0, 5999, 6000, 6001):
        previous = ("🫨" + TEXT * size)[:size]
        content = prompts.summary_input(TITLE, ENTRIES, previous)
        cases.append(
            {
                "id": f"previous-{size}",
                "title": TITLE,
                "entries": entries,
                "previous_summary": previous,
                "previous_codepoints": len(previous),
                "system_prompt": prompts.SUMMARY_SYSTEM_PROMPT,
                "content": content,
            }
        )
    return cases


def chat_cases():
    cases = []
    for name, history, memory in [
        ("no-history", [], None),
        ("prior-turns", HISTORY, None),
        ("compressed-history", HISTORY, {"summary": "已确认预算。", "through_message": 2}),
    ]:
        messages = chat.build_chat_messages(REFERENCE_TEXT, history, QUESTION, memory=memory)
        cases.append(
            {
                "id": name,
                "meeting_context": REFERENCE_TEXT,
                "history": [asdict(m) for m in history],
                "question": QUESTION,
                "memory": memory,
                "system_prompt": chat.CHAT_SYSTEM_PROMPT,
                "messages": messages,
                "messages_json": wire_json(messages),
                "estimated_tokens": chat.estimate_tokens(messages),
            }
        )
    return cases


def compression_cases():
    cases = []
    for name, history in [
        ("short", HISTORY[:2]),
        (
            "split-large-message",
            [
                chat.ChatMessage(1, "r1", "user", TEXT * 500, "completed", "", MODEL, "", 2),
                HISTORY[1],
            ],
        ),
    ]:
        previous = "此前已确认讨论范围。"
        context_tokens = 8192
        reply = "已确认预算。"
        model = ScriptedChat([reply] * 32)
        summary = chat_context.compress_messages(model, history, previous, context_tokens, Event())
        cases.append(
            {
                "id": name,
                "history": [asdict(message) for message in history],
                "previous_summary": previous,
                "context_tokens": context_tokens,
                "system_prompt": chat_context.COMPACTION_PROMPT,
                "mock_reply": reply,
                "requests": model.requests,
                "request_jsons": [wire_json(m) for m in model.requests],
                "summary": summary,
            }
        )
    return cases


def request_client(protocol, system_prompt, effort):
    return offline_client(
        client.SummarySettings(
            BASE_URL,
            MODEL,
            FAKE_KEY,
            protocol=protocol,
            system_prompt=system_prompt,
            reasoning_effort=effort,
        )
    )


def request_cases(summary, conversation, compression):
    cases = []
    for protocol in PROTOCOL_LABELS:
        model = request_client(protocol, prompts.SUMMARY_SYSTEM_PROMPT, "max")
        model.summarize(TITLE, ENTRIES)
        (request,) = model._opener.requests
        assert not (json.loads(request["body_json"]).keys() & REASONING_KEYS)
        cases.append(
            {
                "id": f"{protocol}-summary",
                "operation": "summary",
                "method": "body",
                "protocol": protocol,
                "reasoning_effort": "max",
                "system_prompt": prompts.SUMMARY_SYSTEM_PROMPT,
                "content": summary["content"],
                "request": request,
            }
        )
        for operation, system_prompt, messages in [
            ("chat", chat.CHAT_SYSTEM_PROMPT, conversation["messages"]),
            ("compression", chat_context.COMPACTION_PROMPT, compression["requests"][0]),
        ]:
            for effort in EFFORTS:
                model = request_client(protocol, system_prompt, effort)
                model.chat(messages)
                (request,) = model._opener.requests
                cases.append(
                    {
                        "id": f"{protocol}-{operation}-{effort}",
                        "operation": operation,
                        "method": "conversation_body",
                        "protocol": protocol,
                        "reasoning_effort": effort,
                        "system_prompt": system_prompt,
                        "messages": messages,
                        "request": request,
                    }
                )
    return cases


def translation_cases():
    cases = []
    for protocol in PROTOCOL_LABELS:
        profile = SimpleNamespace(**HTTP_PARAMETERS, protocol=protocol)
        with patch.object(translation, "create_summary_client", offline_client):
            translator = translation.ApiTranslator(profile)
        for source_language, target_language in (
            ("auto", "zh"),
            ("zh", "en"),
            ("English", "ja"),
            ("中文", "zh"),
        ):
            translator.client._opener.requests.clear()
            result = translator.translate(TEXT, source_language, target_language)
            requests = translator.client._opener.requests
            assert len(requests) == int(source_language != "中文")
            request = requests[0] if requests else None
            if request is not None:
                assert not (json.loads(request["body_json"]).keys() & REASONING_KEYS)
            cases.append(
                {
                    "id": f"{protocol}-{source_language}-{target_language}",
                    "method": "body",
                    "protocol": protocol,
                    "system_prompt": translation.TRANSLATION_PROMPT,
                    "text": TEXT,
                    "source_language": source_language,
                    "target_language": target_language,
                    "request": request,
                    "result": result,
                }
            )
    return cases


def reference_cases():
    edge_keyword = "甲" + "文" * 78 + "乙"
    split_entries = [
        TranscriptEntry(1, "split", 0.0, 9.25, "🫨" * 598 + "Ｃe\u0301 ＳＴＲＡẞＥ"),
        ENTRIES[1],
        TranscriptEntry(3, "edge", 20.0, 21.0, "🫨" * 599 + edge_keyword),
    ]
    cases = []
    for name, title, entries, searches in [
        ("empty", TITLE, [], [["交付"]]),
        ("entries", TITLE, ENTRIES, [["ａｂｃ"], ["CAFÉ"], ["不存在"]]),
        (
            "cross-chunk",
            TEXT * 30,
            split_entries,
            [["cé"], ["strasse"], ["STRASSE", "交付"], [edge_keyword]],
        ),
    ]:
        ref = MeetingReference(MEETING_ID, title, entries)
        search_results = []
        for terms in searches:
            for cursor, limit in [(0, 1), (1, 1)]:
                result = ref.search(terms, cursor=cursor, limit=limit)
                search_results.append(
                    {
                        "terms": terms,
                        "cursor": cursor,
                        "limit": limit,
                        "result_json": wire_json(result),
                    }
                )
        cases.append(
            {
                "id": name,
                "meeting_id": MEETING_ID,
                "title": title,
                "entries": [asdict(entry) for entry in entries],
                "overview_json": ref.overview(),
                "directory_json": wire_json(ref.directory()),
                "read_json": wire_json(ref.read()),
                "searches": search_results,
            }
        )
    return cases


def meeting_agent_cases():
    reference = MeetingReference(MEETING_ID, TITLE, ENTRIES)
    messages = chat.build_chat_messages(REFERENCE_TEXT, HISTORY, QUESTION)
    answer = {"text": "周五交付。", "citations": [1]}
    findings = {"findings": [{"text": "已确定交付日。", "citations": [1]}]}
    scan_replies = [findings, answer, answer]
    cases = []
    for name, full_context, replies in [
        ("direct", True, [answer]),
        (
            "targeted",
            False,
            [
                {"mode": "targeted"},
                {"action": "directory", "cursor": 1},
                {"action": "search", "terms": ["交付"], "notes": "核对日期"},
                {"action": "read", "cursor": 99},
                {"action": "read", "cursor": 1},
                {"action": "answer", **answer},
                answer,
            ],
        ),
        ("global-scan", False, [{"mode": "global"}, *scan_replies]),
        ("targeted-scan", False, [{"mode": "targeted"}, {"action": "scan"}, *scan_replies]),
    ]:
        model = ScriptedChat(map(wire_json, replies))
        agent = meeting_agent.MeetingAgent(reference, model, full_context=full_context)
        usage = agent.input_usage(messages)
        progress = []
        result = agent.answer(messages, Event(), progress.append, request_id="agent-fixture")
        assert len(model.requests) == len(replies)
        cases.append(
            {
                "id": name,
                "meeting_id": MEETING_ID,
                "title": TITLE,
                "entries": [asdict(entry) for entry in ENTRIES],
                "system_prompt": meeting_agent.AGENT_PROMPT,
                "full_context": full_context,
                "context_tokens": agent.context_tokens,
                "max_calls": agent.max_calls,
                "messages": messages,
                "usage": usage,
                "steps": [
                    {"messages_json": wire_json(request), "reply_json": wire_json(reply)}
                    for request, reply in zip(model.requests, replies, strict=True)
                ],
                "result": result,
                "progress": progress,
            }
        )
    return cases


def preview_cases():
    cases = []
    for name, require_action, chunks in [
        ("split-surrogate-pair", False, [r'{"text":"中\ud83', r"d", r"\udc", 'bb"}']),
        ("lone-high-surrogate", False, [r'{"text":"前\ud83d', '后"}']),
        ("lone-low-surrogate", False, [r'{"text":"\udcbb', '后"}']),
        ("delayed-action", True, ['{"text":"中🫨"', ',"action":"ans', 'wer"}']),
        ("non-answer-action", True, ['{"action":"search"', ',"text":"不应预览"}']),
        ("fenced-and-escaped", False, ["  ```JSON", '\n {"text":"引号', r"\"", r"\n", 'é"}']),
        ("only-top-level", False, ['{"nested":{"text":"隐藏"}', ',"text":"正文"}']),
        ("raw-invalid-quote", False, ['{"text":"前缀', "\\q", '"}']),
    ]:
        raw = ""
        steps = []
        for chunk in chunks:
            raw += chunk
            steps.append(
                {"delta": chunk, "preview": answer_preview(raw, require_action=require_action)}
            )
        cases.append({"id": name, "require_action": require_action, "steps": steps})
    return cases


def budget_cases():
    cases = []
    for label, text in [
        ("ascii-4", "abcd"),
        ("ascii-5", "abcde"),
        ("cutoff", "\u02ff\u0300"),
        ("han", "会议"),
        ("emoji", "🫨"),
        ("combining", "e\u0301"),
        ("precomposed", "é"),
        ("zwj", "👩‍💻"),
        ("mixed", TEXT),
    ]:
        cases.append(
            {
                "id": label,
                "kind": "text_tokens",
                "text": text,
                "codepoints": len(text),
                "tokens": chat_context.text_tokens(text),
            }
        )
    for label, text in [
        ("model-exact", "🫨" * 1024),
        ("model-over", "🫨" * 1025),
        ("model-control", "a👩‍💻"),
        ("model-surrounding-spaces", "  模型🫨  "),
    ]:
        cases.append(
            {
                "id": label,
                "kind": "agent_model_id",
                "text": text,
                "codepoints": len(text),
                "model_id": _model_id(text),
            }
        )
    with (
        TemporaryDirectory(prefix="s3-golden-batch-") as directory,
        closing(MeetingStore.create(directory, TITLE)) as store,
    ):
        entry = TranscriptEntry(1, "exact", 0.0, 1.0, "")
        text = (TEXT * 12000)[: 12000 - len(entry.markdown())]
        store.append(entry.source_key, entry.start_seconds, entry.end_seconds, text)
        store.append("next", 1.0, 2.0, "次条")
        cases.append(
            {
                "id": "summary-batch-exact",
                "kind": "pending_batch",
                "max_chars": 12000,
                "entries": [asdict(entry) for entry in store.entries()],
                "through": store.last_entry,
                "selected": [e.id for e in store.pending_batch(store.last_entry)],
            }
        )
    with (
        TemporaryDirectory(prefix="s3-golden-batch-") as directory,
        closing(MeetingStore.create(directory, TITLE)) as store,
    ):
        extra = store.append("oversized", 0.0, 1.0, text + "🫨")
        try:
            store.pending_batch(extra.id)
        except ValueError as error:
            cases.append(
                {
                    "id": "summary-batch-over",
                    "kind": "pending_batch",
                    "max_chars": 12000,
                    "entries": [asdict(entry) for entry in store.entries()],
                    "through": extra.id,
                    "error": str(error),
                }
            )
        else:
            raise AssertionError("expected oversized entry error")
    return cases


def notes_cases():
    questions = {"collapsed-title": "　" + (TEXT + "\n\t") * 20, "empty-title": " \t "}
    cases = []
    with TemporaryDirectory(prefix="s3-golden-note-") as directory:
        root = Path(directory)
        with closing(MeetingStore.create(root / "data/meetings", TITLE)) as store:
            meeting_id = store.metadata["id"]
            with closing(chat.ChatHistory(store.directory)) as history:
                for name, question in questions.items():
                    history.begin(name, question, MODEL, 0)
                    history.finish(name, "completed", text=CHAT_RESULT)
            notes = NotesService(root)
            for name, question in questions.items():
                note = notes.from_chat(meeting_id, name)
                cases.append(
                    {
                        "id": name,
                        "question": question,
                        "answer": CHAT_RESULT,
                        "title": note["title"],
                        "content": note["content"],
                    }
                )
    return cases


def meeting_fixtures():
    summary, conversation, compression = summary_cases(), chat_cases(), compression_cases()
    return {
        f"{MEETINGS}/summary_prompts.json": json_fixture(
            (prompts.summary_input, (prompts, "SUMMARY_SYSTEM_PROMPT"), TranscriptEntry.markdown),
            {"previous_codepoints": [0, 5999, 6000, 6001]},
            summary,
        ),
        f"{MEETINGS}/http_requests.json": json_fixture(
            (
                *BODY_SOURCES,
                *CONVERSATION_SOURCES,
                client.HttpSummaryClient._perform_request,
                client.HttpSummaryClient.summarize,
                client.HttpSummaryClient.chat,
            ),
            {**HTTP_PARAMETERS, "efforts": EFFORTS},
            request_cases(summary[0], conversation[1], compression[0]),
        ),
        f"{MEETINGS}/chat_prompts.json": json_fixture(
            (chat.build_chat_messages, chat.estimate_tokens, (chat, "CHAT_SYSTEM_PROMPT")),
            {"histories": ["empty", "completed plus failed", "checkpoint 2"]},
            conversation,
        ),
        f"{MEETINGS}/compression.json": json_fixture(
            (chat_context.compress_messages, (chat_context, "COMPACTION_PROMPT")),
            {"model": "scripted", "context_tokens": 8192},
            compression,
        ),
        f"{MEETINGS}/reference.json": json_fixture(
            (
                MeetingReference.__init__,
                MeetingReference.overview,
                MeetingReference.directory,
                MeetingReference.read,
                MeetingReference.search,
            ),
            {"snapshot": "empty, two entries, and a cross-chunk match"},
            reference_cases(),
        ),
        f"{MEETINGS}/meeting_agent.json": json_fixture(
            (
                meeting_agent.MeetingAgent.answer,
                meeting_agent.MeetingAgent.input_usage,
                meeting_agent.MeetingAgent._messages,
                meeting_agent.MeetingAgent._scan,
                meeting_agent.MeetingAgent._verify,
                (meeting_agent, "AGENT_PROMPT"),
            ),
            {
                "client": "scripted",
                "request_id": "agent-fixture",
                "context_tokens": 272000,
                "max_calls": 256,
            },
            meeting_agent_cases(),
        ),
        f"{MEETINGS}/answer_preview.json": json_fixture(
            (answer_preview,),
            {"input": "append each delta; surrogate escapes are raw JSON text"},
            preview_cases(),
        ),
        f"{MEETINGS}/codepoint_budgets.json": json_fixture(
            (chat_context.text_tokens, _model_id, MeetingStore.pending_batch),
            {
                "token_cutoff": "U+02FF",
                "model_id_codepoints": 1024,
                "summary_batch_codepoints": 12000,
            },
            budget_cases(),
        ),
        f"{SERVICE}/translation.json": json_fixture(
            (
                (translation, "TRANSLATION_PROMPT"),
                translation.ApiTranslator.translate,
                client.HttpSummaryClient._perform_request,
                *BODY_SOURCES,
            ),
            {**HTTP_PARAMETERS, "transport": "recorded in memory"},
            translation_cases(),
        ),
        f"{SERVICE}/note_titles.json": json_fixture(
            (NotesService.from_chat, chat.ChatHistory.begin, chat.ChatHistory.finish),
            {"meeting_title": TITLE, "title_codepoints": 80, "storage": "temporary SQLite"},
            notes_cases(),
        ),
    }
