"""Version 1 request routing and JSON conversion, without GUI dependencies."""

from dataclasses import asdict, is_dataclass
from pathlib import Path

from livecaptions_service import InputSelection
from livecaptions_service.presentation import semantic_lines


def json_default(value):
    if is_dataclass(value):
        return asdict(value)
    if isinstance(value, Path):
        return str(value)
    raise TypeError(type(value).__name__)


class Router:
    def __init__(self, service):
        self.service = service

    def dispatch(self, method, params):
        if method == "chat.cancel" and ("meeting_id" in params or "request_id" in params):
            request_id = params.get("request_id")
            if not isinstance(request_id, str) or not request_id.strip():
                raise ValueError("问答请求编号无效")
        if "meeting_id" in params and method in {
            "meetings.rename",
            "meetings.content",
            "meetings.export",
            "summary.request",
            "chat.list",
            "chat.usage",
            "chat.send",
            "chat.cancel",
        }:
            target = params["meeting_id"]
            if not isinstance(target, str) or not target:
                raise ValueError("会议标识无效")
            if method == "chat.cancel":
                return self.service.cancel_chat(params.get("request_id"), meeting_id=target)
            with self.service.meeting_command(target):
                return self._dispatch(method, params)
        return self._dispatch(method, params)

    def _dispatch(self, method, params):
        s = self.service
        if method == "hello":
            return {"protocol": 1, "configuration": s.configuration(), "snapshot": s.snapshot()}
        if method == "snapshot":
            return s.snapshot()
        if method == "devices.list":
            return s.devices()
        if method.startswith("notes."):
            return s.note_call(method.removeprefix("notes."), **params)
        if method == "session.start":
            if params.get("participants") is not None:
                raise ValueError("Python 后台不支持区分发言人，请使用 Rust 后台")
            if params.get("resume") is not None:
                raise ValueError("Python 后台不支持文件断点续写，请使用 Rust 后台")
            return s.start(
                params.get("mode", "meeting"),
                title=params.get("title", ""),
                selection=InputSelection(**params.get("selection", {})),
                file=params.get("file"),
            )
        if method == "session.source":
            return s.set_source(params["source"], session_id=params["session_id"])
        if method == "session.stop":
            if "session_id" in params:
                target = params["session_id"]
                if not isinstance(target, str) or not target:
                    raise ValueError("会话标识无效")
                s.stop(cancel=params.get("cancel", False), session_id=target)
            else:
                s.stop(cancel=params.get("cancel", False))
        elif method == "meetings.list":
            return s.list_meetings()
        elif method == "meetings.open":
            return s.open_meeting(params["directory"])
        elif method == "meetings.rename":
            return s.rename_meeting(params["title"])
        elif method == "meetings.delete":
            return s.delete_meeting(params["directory"])
        elif method == "meetings.content":
            return s.meeting_content(params.get("kind", "all"))
        elif method == "meetings.export":
            return s.export_meeting()
        elif method == "chat.list":
            return s.chat_messages()
        elif method == "chat.usage":
            return s.chat_usage(params.get("question", ""))
        elif method == "chat.compress":
            return s.compress_chat(params["meeting_id"])
        elif method == "chat.context.reset":
            return s.configure_chat_context(params["meeting_id"], reset=True)
        elif method == "chat.send":
            return s.send_chat(params["question"])
        elif method == "chat.cancel":
            return s.cancel_chat(params.get("request_id"))
        elif method == "chat.configure":
            s.configure_chat(
                params.get("api_profile_id"),
                params.get("context_tokens"),
                model=params.get("model"),
                reasoning_effort=params.get("reasoning_effort"),
            )
        elif method == "summary.request":
            return s.summarize_now()
        elif method == "schedule.set":
            s.configure_schedule(params["minutes"], params["automatic"])
        elif method == "configuration.get":
            return s.configuration()
        elif method == "recordings.preview":
            return s.preview_recording_retention(params["mode"], params.get("count", 10))
        elif method == "recordings.configure":
            return s.configure_recording_retention(
                params["mode"], params.get("count", 10), confirmation=params.get("confirmation")
            )
        elif method == "models.list":
            return s.model_inventory()
        elif method == "models.configure":
            return s.configure_models(
                params["selected_model"],
                params.get("source", "huggingface"),
                params.get("directory"),
                params.get("model_file"),
                params.get("device"),
            )
        elif method == "models.download":
            return s.download_models()
        elif method == "models.cancel":
            if "target" in params or "generation" in params:
                target, generation = params.get("target"), params.get("generation")
                if not target or type(generation) is not int:
                    raise ValueError("取消下载需要目标和代次")
                s.models.cancel(target, generation)
            else:
                s.models.cancel()
        elif method == "profiles.save":
            s.set_api_profiles(params["profiles"], params["selected_id"])
        elif method == "profiles.select":
            s.select_api_profile(params["id"])
        elif method == "profiles.models":
            return s.api_models(
                params["base_url"],
                params.get("api_key", ""),
                params.get("protocol", "chat_completions"),
            )
        elif method == "profiles.agent_version":
            return s.agent_version(params["connection"], params.get("executable", ""))
        elif method == "profiles.agent_catalog":
            return s.agent_catalog(
                params["connection"],
                params.get("executable", ""),
                params.get("include_models", True),
            )
        elif method == "templates.save":
            s.set_templates(params["templates"], params["selected_id"])
        elif method == "templates.defaults":
            return s.default_templates()
        elif method == "appearance.set":
            s.set_appearance(params["mode"])
        elif method == "window.configure":
            s.configure_window(params["close_to_tray"])
        elif method == "captions.configure":
            s.configure_captions(params)
        elif method == "captions.watch":
            return s.watch_captions(params["enabled"])
        elif method == "subtitle.split":
            # Frontends supply actual glyph widths; semantic rules stay in the core library.
            widths = params.get("glyph_widths", {})
            return semantic_lines(
                params["text"], params["width"], lambda text: sum(widths.get(c, 12) for c in text)
            )
        elif method == "shutdown":
            s.close()
            return {"closed": True}
        else:
            raise ValueError("不支持的接口方法")
        return True
