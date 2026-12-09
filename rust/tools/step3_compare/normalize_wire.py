"""Step 2 matching with Step 3 generated IDs and runtime timing fields."""

import re
from decimal import Decimal

from processes import first_difference, step2_compare

MEETING_DIRECTORY = step2_compare.MEETING_DIRECTORY
TIMESTAMP = step2_compare.TIMESTAMP
TIMESTAMP_FIELDS = step2_compare.TIMESTAMP_FIELDS
UUID = step2_compare.UUID
UUID_FIELDS = step2_compare.UUID_FIELDS

GENERATED_FIELDS = UUID_FIELDS | {"group_id", "source_request_id", "activity_request_id"}
CONTENT_TIME = re.compile(rf"\A(# [^\r\n]*\r?\n\r?\n开始时间：)({TIMESTAMP.pattern})(?=\n|\r|$)")


class Aliases:
    def __init__(self, root):
        self.values = {}
        self.root = re.compile(rf"(?<![\w.\\/]){re.escape(str(root))}(?=[\\/\s'\"]|$)")
        self.meeting_dir = re.compile(
            r"(<root>[\\/]data[\\/]meetings[\\/])" + MEETING_DIRECTORY.pattern
        )

    def assign(self, category, value):
        values = self.values.setdefault(category, {})
        return values.setdefault(value, f"<{category}:{len(values) + 1}>")

    def time(self, value):
        return self.assign("timestamp", value)

    def uuid(self, value):
        return self.assign("uuid", value)

    def content(self, text):
        return CONTENT_TIME.sub(lambda match: match[1] + self.time(match[2]), text)

    def value(self, value, field=None, *, generated_id=False, preview_token=False):
        if isinstance(value, dict):
            if field == "result" and value.keys() == {"text"} and isinstance(value["text"], str):
                return {"text": self.value(self.content(value["text"]))}
            has_id = (
                {"id", "title", "started_at"} <= value.keys()
                or {"id", "title", "directory", "current"} <= value.keys()
                or {"id", "title", "created_at", "updated_at"} <= value.keys()
            )
            preview = {"token", "deletion_count", "total_bytes"} <= value.keys()
            chat_row = {"request_id", "role", "through_entry"} <= value.keys()
            normalized = {}
            for key, child in value.items():
                if (
                    chat_row
                    and key == "created_at"
                    and isinstance(child, str)
                    and TIMESTAMP.fullmatch(child)
                ):
                    # Two INSERTs can share a microsecond. Keep the timestamp stable
                    # for the same row without equating the clocks of different rows.
                    normalized[key] = self.assign(
                        "chat-time",
                        (value["request_id"], value["role"], child),
                    )
                else:
                    normalized[key] = self.value(
                        child,
                        key,
                        generated_id=key == "id" and has_id,
                        preview_token=key == "token" and preview,
                    )
            return normalized
        if isinstance(value, list):
            return [self.value(item) for item in value]
        if isinstance(value, str):
            if (generated_id or preview_token or field in GENERATED_FIELDS) and UUID.fullmatch(
                value
            ):
                return self.uuid(value)
            if field in TIMESTAMP_FIELDS and TIMESTAMP.fullmatch(value):
                return self.time(value)
            value = self.root.sub("<root>", value)
            return self.meeting_dir.sub(
                lambda match: match[1] + self.assign("meeting-dir", match[2]),
                value,
            )
        return value

    def frames(self, frames):
        output = []
        for frame in frames:
            preserved = "seq" if frame["type"] == "event" else "id"
            frame = {
                key: child if key == preserved else self.value(child, key)
                for key, child in frame.items()
            }
            # Only wall-clock durations of startup progress vary. Transcript and
            # recording time, context durations, seq and snapshot.sequence stay exact.
            if frame.get("name") == "progress":
                seconds = frame["payload"].get("seconds")
                if type(seconds) in {int, Decimal}:
                    frame["payload"]["seconds"] = Decimal("0.0")
            output.append(frame)
        return output


def compare_runs(expected, actual):
    for key in expected:
        if difference := first_difference(expected[key], actual[key], f"$[{key!r}]"):
            return difference
    return None
