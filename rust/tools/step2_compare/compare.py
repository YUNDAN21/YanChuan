"""Compare JSONL streams while preserving wire types, key order, and event order."""

import json
import re
from decimal import Decimal
from pathlib import Path

UUID = re.compile(r"[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}")
TIMESTAMP = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{6})?\+00:00")
MEETING_DIRECTORY = re.compile(r"(\d{8}T\d{6}Z-[0-9a-f]{8})(?=[\\/\s'\"]|$)")
TIMESTAMP_FIELDS = {"started_at", "ended_at", "created_at", "updated_at", "timestamp"}
UUID_FIELDS = {"session_id", "meeting_id", "request_id", "attempt"}
WIRE_TOKEN = re.compile(r'"(?:[^"\\]|\\.)*"|[:,]|[^\s":,]+')


def _invalid_constant(value):
    raise ValueError(f"不是有限 JSON 数值：{value}")


def _unique_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("协议输出包含重复键")
    return value


def decode_json(line):
    # Decimal retains the precision and JSON type of numbers on the wire.
    return json.loads(
        line,
        parse_float=Decimal,
        parse_constant=_invalid_constant,
        object_pairs_hook=_unique_object,
    )


def has_wire_spacing(line):
    """Check Python separators and string escapes without round-tripping numeric literals."""
    parts = []
    for token in WIRE_TOKEN.findall(line):
        if token.startswith('"'):
            token = json.dumps(json.loads(token), ensure_ascii=False)
        parts.append(token + " " if token in {":", ","} else token)
    return line == "".join(parts)


def first_difference(left, right, path="$"):
    if type(left) is not type(right):
        return f"{path} 类型不同（{_kind(left)} / {_kind(right)}）"
    if isinstance(left, dict):
        if list(left) != list(right):
            return f"{path} 键集合或键序不同（{list(left)!r} / {list(right)!r}）"
        pairs = ((left[key], right[key], f"{path}[{key!r}]") for key in left)
    elif isinstance(left, (list, tuple)):
        pairs = ((a, b, f"{path}[{index}]") for index, (a, b) in enumerate(zip(left, right)))
    elif isinstance(left, bytes):
        if left == right:
            return None
        offset = next(
            (index for index, (a, b) in enumerate(zip(left, right)) if a != b),
            min(len(left), len(right)),
        )
        return f"{path} 从字节 {offset} 开始不同（共 {len(left)} / {len(right)} 字节）"
    else:
        if left == right and (
            not isinstance(left, Decimal) or left.is_signed() == right.is_signed()
        ):
            return None
        if path.endswith(("['message']", "['code']")):
            return f"{path} 值不同（{left!r} / {right!r}）"
        return f"{path} 值不同"

    for a, b, child_path in pairs:
        if difference := first_difference(a, b, child_path):
            return difference
    if len(left) != len(right):
        return f"{path} 长度不同（{len(left)} / {len(right)}）"
    return None


def _kind(value):
    if isinstance(value, Decimal):
        return "float"
    return type(value).__name__


def normalize(messages, root: Path):
    """Assign placeholders by first occurrence so repeated IDs still have to match."""
    aliases: dict[str, dict[str, str]] = {}
    root = str(root)
    root_pattern = re.compile(rf"(?<![\w.\\/]){re.escape(root)}(?=[\\/\s'\"]|$)")
    meeting_path = re.compile(r"(<root>[\\/]data[\\/]meetings[\\/])" + MEETING_DIRECTORY.pattern)

    def alias(kind, value):
        values = aliases.setdefault(kind, {})
        return values.setdefault(value, f"<{kind}:{len(values) + 1}>")

    def visit(value, key=None, *, meeting_id=False, token=False):
        if isinstance(value, dict):
            if key == "result" and value.keys() == {"text"} and isinstance(value["text"], str):
                text = re.sub(
                    rf"\A(# [^\n]*\n\n开始时间：)({TIMESTAMP.pattern})(?=\n|$)",
                    lambda match: match[1] + alias("timestamp", match[2]),
                    value["text"],
                )
                return {"text": visit(text)}
            metadata = {"id", "title", "started_at"} <= value.keys()
            deletion = {"id", "title", "directory", "current"} <= value.keys()
            preview = {"token", "deletion_count", "total_bytes"} <= value.keys()
            return {
                k: visit(
                    v,
                    k,
                    meeting_id=k == "id" and (metadata or deletion),
                    token=k == "token" and preview,
                )
                for k, v in value.items()
            }
        if isinstance(value, list):
            return [visit(item) for item in value]
        if isinstance(value, str):
            if (meeting_id or key in UUID_FIELDS or token) and UUID.fullmatch(value):
                return alias("uuid", value)
            if key in TIMESTAMP_FIELDS and TIMESTAMP.fullmatch(value):
                return alias("timestamp", value)
            value = root_pattern.sub("<root>", value)
            return meeting_path.sub(lambda match: match[1] + alias("meeting-dir", match[2]), value)
        return value

    normalized = []
    for frame in messages:
        preserved_key = "seq" if frame["type"] == "event" else "id"
        normalized.append(
            {
                key: value if key == preserved_key else visit(value, key)
                for key, value in frame.items()
            }
        )
    return normalized


def summarize(messages):
    responses = [message for message in messages if message["type"] == "response"]
    errors = sum("error" in message for message in responses)
    return f"{len(responses)} 条响应（{errors} 条错误），{len(messages) - len(responses)} 条事件"
