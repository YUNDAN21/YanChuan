"""Create, hand off and reopen isolated Step 3 data in both backend directions."""

import re
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

from fake_http import FakeAI
from fixtures import configure, native_fixture
from normalize_wire import Aliases, compare_runs
from processes import (
    KEY,
    CheckError,
    first_difference,
    open_wire,
    parser_and_backends,
    stage_agents,
)
from scenarios import DEFAULT, equal, file_start, open_meeting, send, terminal, wait_summary

MEETING_TABLES = (
    "meeting",
    "transcript",
    "summary",
    "summary_error",
    "chat_message",
    "chat_context",
)
NOTES_TABLES = ("note_group", "note")
EXPORTS = ("meeting.json", "transcript.md", "summaries.md")
TITLE = "交叉读写会议"
RECOVERY = "接手后重新总结"
NOTE = "用户编辑后的摘录"
STEPS = ("建库并写入", "读回并修改", "重开复核")


def rows(path, tables):
    uri = path.as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.row_factory = sqlite3.Row
        equal([("ok",)], [tuple(row) for row in db.execute("PRAGMA integrity_check")], "$integrity")
        equal([], db.execute("PRAGMA foreign_key_check").fetchall(), "$foreign_keys")
        schema = db.execute(
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name"
        ).fetchall()
        result = {"schema": [tuple(row) for row in schema]}
        for table in tables:
            # Names are the fixed table lists above. SELECT * also detects schema additions.
            result[table] = [dict(row) for row in db.execute(f"SELECT * FROM {table} ORDER BY id")]
        return result


def artifacts(root, directory, aliases):
    meeting = rows(directory / "meeting.sqlite3", MEETING_TABLES)
    notes = rows(root / "data/notes.sqlite3", NOTES_TABLES)
    (metadata,) = meeting["meeting"]
    raw = {name: (directory / name).read_bytes() for name in EXPORTS}
    normalized = {}
    for name, data in raw.items():
        if name == "meeting.json":
            for field in ("id", "started_at", "ended_at"):
                original = metadata[field]
                value = aliases.uuid(original) if field == "id" else aliases.time(original)
                pattern = (
                    rb'("' + field.encode() + rb'": ")' + re.escape(original.encode()) + rb'(")'
                )
                data, count = re.subn(
                    pattern,
                    rb"\g<1>" + value.encode() + rb"\g<2>",
                    data,
                )
                equal(1, count, f"$export.{name}.{field}")
        else:
            stamp = metadata["started_at"].encode()
            pattern = rb"\A(#[^\r\n]*\r?\n\r?\n" + "开始时间：".encode() + rb")" + re.escape(stamp)
            data, count = re.subn(
                pattern,
                lambda match: match[1] + aliases.time(metadata["started_at"]).encode(),
                data,
            )
            equal(1, count, f"$export.{name}.started_at")
        normalized[name] = data
    if any(KEY.encode() in data for data in raw.values()):
        raise CheckError("导出包含测试密钥")

    # Random UUID sorting can differ across lanes. Note IDs are already bound
    # from JSONL in logical creation order, so use that same identity for rows.
    normalized_notes = {
        "schema": notes["schema"],
        **{
            table: sorted(aliases.value(notes[table]), key=lambda row: row["id"])
            for table in NOTES_TABLES
        },
    }
    return {"meeting": aliases.value(meeting), "notes": normalized_notes, "exports": normalized}, (
        meeting,
        notes,
        raw,
    )


def answer(wire, ai, number):
    reply = ai.add(
        DEFAULT,
        "direct",
        {
            "text": f"第 {number} 轮：记录包含待交付事项，后续须复核并确认实际状态。",
            "citations": [0],
        },
        held=True,
    )
    start, submitted = send(wire, f"第 {number} 轮：请复核交付事项与记录来源。")
    reply.allow(wire.backend.timeout)
    terminal(wire, start, submitted)
    return submitted["request_id"]


def compact(wire, ai, meeting, through):
    start = len(wire.frames)
    reply = ai.add(DEFAULT, "compression", f"已核对到 {through}", held=True)
    wire.ask("chat.compress", meeting_id=meeting)
    reply.allow(wire.backend.timeout)
    state = wire.expect(
        "chat.updated",
        lambda payload: payload["context"]["status"] == "completed",
        start=start,
    )["context"]
    equal(through, state["through_message"], "$matrix.through_message")


def summary(wire, ai, *, fail=False):
    start = len(wire.frames)
    reply = ai.add(
        DEFAULT,
        "summary",
        RECOVERY,
        held=True,
        status=401 if fail else 200,
    )
    equal(True, wire.ask("summary.request"), "$matrix.summary.request")
    reply.allow(wire.backend.timeout)
    wait_summary(
        wire,
        start,
        error="AI 服务：认证失败，请检查 API 密钥（HTTP 401）。" if fail else None,
    )


def list_and_open(wire, directory, stage):
    meetings = wire.ask("meetings.list")
    equal(1, len(meetings), "$matrix.meetings.list")
    (metadata,) = meetings
    equal(str(directory), metadata["directory"], "$matrix.meetings.directory")
    equal("合成录音" if stage < 2 else TITLE, metadata["title"], "$matrix.meetings.title")
    return open_meeting(wire, directory)


def write_first(wire, ai):
    configure(wire, DEFAULT, ai.origin)
    file_start(wire)
    (directory,) = (wire.root / "data/meetings").iterdir()
    meeting = list_and_open(wire, directory, 0)
    summary(wire, ai, fail=True)
    requests = [answer(wire, ai, index) for index in range(1, 4)]
    compact(wire, ai, meeting, 2)
    wire.ask("notes.from_chat", meeting_id=meeting, request_id=requests[0])
    return directory


def read_existing(wire, directory, stage):
    meeting = list_and_open(wire, directory, stage)
    history = wire.ask("chat.list")
    messages = history["messages"]
    equal(["completed"] * (6 if stage == 1 else 8), [m["status"] for m in messages], "$matrix.chat")
    equal(2 if stage == 1 else 4, history["context"]["through_message"], "$matrix.context")
    group = wire.ask("notes.meeting_group", meeting_id=meeting)
    notes = wire.ask("notes.list", group_id=group["id"])
    equal(1, len(notes), "$matrix.notes")
    (note,) = notes
    equal(messages[0]["request_id"], note["source_request_id"], "$matrix.note.source")
    snapshot = wire.ask("snapshot")["meeting"]
    equal(0 if stage == 1 else 1, snapshot["metadata"]["summary_cursor"], "$matrix.summary_cursor")
    equal(1, len(snapshot["summary_errors"]), "$matrix.summary_errors")
    equal(
        [] if stage == 1 else [RECOVERY],
        [item["text"] for item in snapshot["summaries"]],
        "$matrix.summary",
    )
    if stage == 2:
        equal(NOTE, note["content"], "$matrix.note.edited")
    return meeting, note


def run_stage(backend, root, directory, index, ai, agents, native):
    with ai.capture() as bodies, open_wire(backend, root, agents, native=native) as wire:
        equal(0, wire.ask("hello")["snapshot"]["sequence"], "$hello.sequence")
        if index == 0:
            directory = write_first(wire, ai)
        else:
            meeting, note = read_existing(wire, directory, index)
            if index == 1:
                wire.ask("meetings.rename", title=TITLE)
                answer(wire, ai, 4)
                compact(wire, ai, meeting, 4)
                summary(wire, ai)
                wire.ask("notes.update", note_id=note["id"], title="已核对", content=NOTE)
                equal({"success": True, "error": ""}, wire.ask("meetings.export"), "$matrix.export")
        wire.ask("meetings.list")
        wire.ask("meetings.content")
    aliases = Aliases(root)
    frames = aliases.frames(wire.frames)
    files, raw = artifacts(root, directory, aliases)
    return directory, {"frames": frames, "http": list(bodies), "files": files}, raw


def run_lane(engines, root, ai, fake_agent, native, reference=None):
    root.mkdir()
    agents = stage_agents(root, fake_agent)
    directory = None
    snapshots = []
    previous_raw = None
    passed = True
    label = " → ".join(engine.name for engine in engines)
    for index, backend in enumerate(engines):
        location = f"{label} · {STEPS[index]}"
        try:
            directory, snapshot, raw = run_stage(
                backend, root, directory, index, ai, agents, native
            )
        except (CheckError, OSError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
            raise CheckError(f"{location} · {exc}") from None
        if index == 2 and (difference := first_difference(previous_raw, raw, "$reopened")):
            raise CheckError(f"{location} · 重开改变了持久化内容 {difference}")
        snapshots.append(snapshot)
        previous_raw = raw
        if reference is not None and (difference := compare_runs(reference[index], snapshot)):
            print(f"失败 {location} · {difference}", flush=True)
            passed = False
        else:
            print(f"通过 {location}", flush=True)
    return snapshots, passed


def main():
    args, (python, candidate) = parser_and_backends(__doc__)
    try:
        with TemporaryDirectory(prefix="step3-matrix-") as temporary, FakeAI(args.timeout) as ai:
            root = Path(temporary).resolve()
            native = native_fixture(root / "native")
            baseline, _ = run_lane(
                (python, python, python), root / "reference", ai, args.fake_agent, native
            )
            _, passed = run_lane(
                (python, candidate, python),
                root / "forward",
                ai,
                args.fake_agent,
                native,
                baseline,
            )
            if not args.self_test:
                _, backward = run_lane(
                    (candidate, python, candidate),
                    root / "reverse",
                    ai,
                    args.fake_agent,
                    native,
                    baseline,
                )
                passed &= backward
    except (CheckError, OSError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
        print(f"失败 {exc}")
        return 1
    if passed:
        print("交叉数据矩阵一致，所有后台与假 Agent 已退出。")
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
