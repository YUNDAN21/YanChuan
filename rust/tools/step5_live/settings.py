"""Isolate backend settings and expose only the profile metadata used by checks."""

import json
from dataclasses import dataclass
from pathlib import Path

from reporting import CheckFailed

MEETING_SETTINGS = "meeting-settings.json"
CAPTION_SETTINGS = "caption-settings.json"


@dataclass(frozen=True)
class Profile:
    id: str
    name: str
    connection: str
    protocol: str


@dataclass(frozen=True)
class Selection:
    profiles: dict[str, Profile]
    summary: str
    chat: str
    translation: str | None

    def require_http(self, role):
        profile = self.profiles.get(getattr(self, role))
        if profile is None or profile.connection != "http":
            raise CheckFailed(f"http_{role}_profile_required")
        return profile


def apply_http_profile(meeting, wanted):
    """Select one HTTP profile, by ID or name, for summary, chat and translation."""
    matches = [
        item
        for item in meeting.get("api_profiles") or []
        if item.get("connection", "http") == "http" and wanted in (item["id"], item["name"])
    ]
    if len(matches) != 1:
        raise CheckFailed("http_profile_not_found" if not matches else "http_profile_ambiguous")
    chosen = matches[0]["id"]
    # Only existing keys change, so both backends still accept the isolated copy.
    previous = meeting.get("chat_api_profile") or meeting.get("selected_api_profile", "default")
    meeting["selected_api_profile"] = chosen
    if "chat_api_profile" in meeting:
        meeting["chat_api_profile"] = chosen
    if previous != chosen and "chat_model" in meeting:
        meeting["chat_model"] = ""
    return chosen


def select_profiles(meeting, captions, translation_override=None):
    items = meeting.get("api_profiles")
    if items is None:
        items = [{"id": "default", "name": "默认 API", "protocol": meeting.get("protocol")}]
    profiles = {}
    for item in items:
        profile = Profile(
            item["id"],
            item["name"],
            item.get("connection", "http"),
            item.get("protocol") or "chat_completions",
        )
        if profile.id in profiles:
            raise CheckFailed("duplicate_profile_id")
        profiles[profile.id] = profile
    summary = meeting.get("selected_api_profile", "default")
    chat = meeting.get("chat_api_profile") or summary
    translation = translation_override or captions.get("api_profile_id")
    if not translation:
        translation = next(
            (item.id for item in profiles.values() if item.connection == "http"), None
        )
    return Selection(profiles, summary, chat, translation)


def copy_settings(source: Path, root: Path, redactor, http_profile=None):
    def stage(name, *, optional=False, adjust=None):
        original = source / "data" / name
        try:
            content = original.read_bytes()
        except FileNotFoundError:
            if optional:
                return {}
            raise CheckFailed("meeting_settings_missing") from None
        value = json.loads(content)
        if not isinstance(value, dict):
            raise CheckFailed("settings_not_an_object")
        redactor.collect(value)
        if adjust is not None:
            adjust(value)
            content = json.dumps(value, ensure_ascii=False, indent=2).encode("utf-8")
        (root / "data" / name).write_bytes(content)
        return value

    (root / "data").mkdir()
    chosen = []
    adjust = None
    if http_profile:

        def adjust(value):
            chosen.append(apply_http_profile(value, http_profile))

    meeting = stage(MEETING_SETTINGS, adjust=adjust)
    captions = stage(CAPTION_SETTINGS, optional=True)
    return select_profiles(meeting, captions, chosen[0] if chosen else None)


def lookup_http(configuration, profile):
    candidate = next(
        (item for item in configuration["api_profiles"] if item["id"] == profile.id), None
    )
    if candidate is None or candidate.get("connection") != "http":
        raise CheckFailed("backend_profile_mismatch")
    if candidate.get("protocol") != profile.protocol:
        raise CheckFailed("backend_protocol_mismatch")
    return candidate
