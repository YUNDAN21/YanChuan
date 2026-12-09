"""Record local Agent frames against in-memory scripted pipes."""

import json
from contextlib import nullcontext
from dataclasses import asdict
from types import SimpleNamespace
from unittest.mock import patch

from fixture import MEETINGS, json_fixture, wire_json
from livecaptions_meetings import agent_wire, local_agent
from livecaptions_meetings.agent_process import AgentProcessError

DIRECTORY = r"C:\fixture\agent-session"
MESSAGES = [
    {"role": "user", "content": '原文："预算 42 份" 👩‍💻。'},
    {"role": "assistant", "content": "已确认。"},
    {"role": "user", "content": "请给出交付日期。e\u0301"},
]


class ScriptedPipe:
    def __init__(self, agent, events, stderr, exit_code):
        self.label = local_agent.AGENT_LABELS[agent]
        self.directory = DIRECTORY
        self.frames = []
        self.events = events
        self.stderr_tail = stderr.encode()
        self.stderr_bytes = len(self.stderr_tail)
        self.stdout_lines = 0
        self.process = SimpleNamespace(returncode=exit_code)
        self.input_closed = False

    def lines(self):
        for line in self.events:
            self.stdout_lines += 1
            yield line.encode()

    def send(self, payload):
        self.frames.append(payload.decode())

    def close_input(self):
        self.input_closed = True

    def wait(self):
        return self.process.returncode


def notification(method, params):
    return {"method": method, "params": params}


def codex_replies():
    turn = {"threadId": "thread-fixture", "turnId": "turn-fixture"}
    preview = {"id": "answer-fixture", "type": "agentMessage"}
    return [
        {"id": 1, "result": {}},
        {"id": 2, "result": {"config": {"mcp_servers": {"fixture-only": {"enabled": True}}}}},
        {"id": 3, "result": {"thread": {"id": turn["threadId"], "ephemeral": True}}},
        # A notification may arrive before the turn/start response. It must be replayed.
        notification("item/started", {**turn, "item": preview}),
        {"id": 4, "result": {"turn": {"id": turn["turnId"]}}},
        notification(
            "item/started",
            {
                **turn,
                "item": {"id": "side", "type": "agentMessage", "phase": "commentary"},
            },
        ),
        notification("item/agentMessage/delta", {**turn, "itemId": "side", "delta": "忽略"}),
        notification(
            "item/agentMessage/delta",
            {
                **turn,
                "threadId": "other",
                "itemId": preview["id"],
                "delta": "忽略",
            },
        ),
        notification(
            "item/agentMessage/delta",
            {
                **turn,
                "itemId": preview["id"],
                "delta": "周五",
            },
        ),
        notification(
            "item/agentMessage/delta",
            {
                **turn,
                "itemId": preview["id"],
                "delta": "交付🫨",
            },
        ),
        notification("item/completed", {**turn, "item": {**preview, "text": " 周五交付🫨 "}}),
        notification(
            "turn/completed",
            {
                "threadId": turn["threadId"],
                "turn": {"id": turn["turnId"], "status": "completed"},
            },
        ),
    ]


def agy_replies():
    return [
        {"event": "step_update", "step_update": {"step_type": "tool", "text_delta": "忽略"}},
        {
            "event": "step_update",
            "step_update": {"step_type": "agent_response", "text_delta": "周五"},
        },
        {"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": ""}},
        {
            "event": "step_update",
            "step_update": {"step_type": "agent_response", "text_delta": None},
        },
        {
            "event": "step_update",
            "step_update": {"step_type": "agent_response", "text_delta": "交付🫨"},
        },
        {"event": "result", "result": {"status": "SUCCESS", "response": " 周五交付🫨 "}},
    ]


def wire_case(case_id, agent, options, events, *, stderr="", exit_code=0):
    settings = local_agent.LocalAgentSettings(agent, **options)
    lines = ["non-JSON preamble\n", *(wire_json(event) + "\n" for event in events)]
    pipe = ScriptedPipe(agent, lines, stderr, exit_code)
    executable = rf"C:\fixture\{agent}.exe"
    sent_deltas = []
    with (
        patch.object(local_agent, "_find_executable", return_value=executable),
        patch.object(local_agent, "agent_process", return_value=nullcontext(pipe)) as spawn,
    ):
        model = local_agent.LocalAgentClient(settings)
        try:
            answer = model.stream_chat(
                MESSAGES,
                None,
                on_delta=sent_deltas.append,
                request_id="local-fixture",
            )
            outcome = {"answer": answer}
        except AgentProcessError as error:
            outcome = {"reason": error.reason, "error": str(error)}

    arguments = spawn.call_args.args[0]
    frames = [json.loads(frame) for frame in pipe.frames]
    prompt = (
        next(
            frame["params"]["input"][0]["text"]
            for frame in frames
            if frame.get("method") == "turn/start"
        )
        if agent == "codex" and "answer" in outcome
        else frames[0]["message"]["content"]
        if agent == "agy"
        else None
    )
    return {
        "id": case_id,
        "settings": asdict(settings),
        "messages": MESSAGES,
        "argv": arguments,
        "settings_json": (arguments[arguments.index("--settings") + 1] if agent == "agy" else None),
        "wrapped_prompt": prompt,
        "request_frames": pipe.frames,
        "response_lines": lines,
        "stderr": stderr,
        "exit_code": exit_code,
        "input_closed": pipe.input_closed,
        "deltas": sent_deltas,
        "outcome": outcome,
    }


def agent_fixtures():
    cases = [
        wire_case("codex-default", "codex", {}, codex_replies()),
        wire_case(
            "codex-overrides",
            "codex",
            {
                "model": " fixture-code ",
                "reasoning_effort": "xhigh",
            },
            codex_replies(),
        ),
        wire_case(
            "codex-auth",
            "codex",
            {},
            [
                {"id": 1, "error": {"message": "authentication required"}},
            ],
            exit_code=1,
        ),
        wire_case("codex-early-exit", "codex", {}, []),
        wire_case("agy-default", "agy", {}, agy_replies()),
        wire_case(
            "agy-overrides",
            "agy",
            {
                "model": " 模型🫨 ",
                "reasoning_effort": "high",
                "timeout_seconds": 25.25,
            },
            agy_replies(),
        ),
        wire_case(
            "agy-rate-limit",
            "agy",
            {},
            [
                {"event": "result", "result": {"status": "ERROR", "error": "provider error"}},
            ],
            stderr="RESOURCE_EXHAUSTED",
            exit_code=1,
        ),
        wire_case(
            "agy-bad-result",
            "agy",
            {},
            [
                {"event": "result", "result": {"status": "FAILURE"}},
            ],
        ),
    ]
    return {
        f"{MEETINGS}/local_agent.json": json_fixture(
            (
                local_agent.LocalAgentClient.stream_chat,
                local_agent._agy_options,
                agent_wire._send,
                agent_wire.initialize_codex,
                agent_wire.codex_answer,
                agent_wire.agy_answer,
                agent_wire.agent_failure,
            ),
            {"directory": DIRECTORY, "request_id": "local-fixture", "pipe": "scripted in memory"},
            cases,
        )
    }
