"""Desktop use cases without a UI, network server, or process protocol."""

import logging
import threading
from contextlib import contextmanager
from dataclasses import asdict, replace
from pathlib import Path
from time import monotonic
from uuid import uuid4

from livecaptions_meetings import (
    ChatCoordinator,
    LocalAgentSettings,
    MeetingStore,
    ModelCatalogSettings,
    create_summary_client,
    delete_meeting,
    list_api_models,
    list_meetings,
    local_agent_catalog,
    local_agent_version,
    meeting_for_deletion,
)

from livecaptions_asr.results import StreamEvent

from ._chat import ChatMixin
from ._recordings import RecordingMixin, SessionRecording
from ._settings import SettingsMixin
from ._summaries import SummaryMixin
from ._translation import CaptionTranslationMixin
from .appearance import AppearanceSettings
from .config import MeetingSettings
from .events import ServiceEvent
from .models import ModelManager, ModelSettings
from .notes import NotesService
from .presentation import CaptionHistory
from .runtime import DesktopRuntime, InputSelection
from .startup_trace import StartupTrace
from .translation import ApiTranslator, CaptionSettings

logger = logging.getLogger(__name__)

SHUTDOWN_SUMMARY_SECONDS = 3
MODEL_IDLE_UNLOAD_SECONDS = 10 * 60


class DesktopService(
    SettingsMixin, RecordingMixin, ChatMixin, SummaryMixin, CaptionTranslationMixin
):
    def __init__(
        self,
        root: Path,
        *,
        runtime=None,
        observer=None,
        client_factory=None,
        translator_factory=None,
        chat_client_factory=None,
        model_manager_factory=ModelManager,
        idle_unload_seconds=MODEL_IDLE_UNLOAD_SECONDS,
    ):
        self.root = Path(root).resolve()
        self.notes = NotesService(self.root)
        self.settings_path = self.root / "data/meeting-settings.json"
        self.settings = MeetingSettings.load(self.settings_path)
        self.appearance_path = self.root / "data/meeting-appearance.json"
        self.appearance = AppearanceSettings.load(self.appearance_path)
        self.runtime = runtime or DesktopRuntime(self.root)
        self.observer = observer or (lambda event: None)
        self.client_factory = client_factory or create_summary_client
        self.chat_client_factory = chat_client_factory or create_summary_client
        self.chat = ChatCoordinator(
            lambda payload: self._emit("chat.updated", payload),
            on_preview=lambda payload: self._emit("chat.preview", payload),
            on_activity=lambda payload: self._emit("chat.activity", payload),
        )
        self.store = self.worker = None
        # Meetings no longer shown whose summaries are still draining: directory -> (worker, store).
        self._background = {}
        self.history = CaptionHistory()
        self._lock = threading.RLock()
        self._commands = threading.RLock()
        self._stop = threading.Event()
        self._cancel = threading.Event()
        self._thread = None
        self._runner = None
        self.source = "both"
        self.requested_source = None
        self._sequence = 0
        self.session_id = None
        self.mode = "idle"
        self.state = "idle"
        self.active = False
        self._closing = False
        self._closed = False
        self._close_done = threading.Event()
        self._idle_unload_seconds = idle_unload_seconds
        self._idle_timer = None
        self._runtime_unloaded = False
        self._recording = None
        self._recording_preview = None
        self.summary_state = ""
        self.caption_settings_path = self.root / "data/caption-settings.json"
        self.caption_settings = CaptionSettings.load(self.caption_settings_path)
        self.translator_factory = translator_factory or ApiTranslator
        self.translation_worker = None
        self.translation_units = {}
        self._pending_unit_keys = set()
        self.translations = {}
        self.translation_state = ""
        self._translation_fingerprint = None
        self._source_language = "auto"
        self._translation_available = False
        self._captions_watched = False
        self.models = model_manager_factory(
            self.root, lambda payload: self._emit("models.download", payload)
        )
        if hasattr(self.runtime, "device"):
            self.models.settings = replace(self.models.settings, device=self.runtime.device)
        self._recover_recordings()

    def model_inventory(self):
        return self.models.inventory()

    def api_models(self, base_url, api_key="", protocol="chat_completions"):
        """Discover from an editor draft without saving it or changing active clients."""
        return list_api_models(ModelCatalogSettings(base_url, api_key, protocol))

    def agent_version(self, connection, executable=""):
        return local_agent_version(LocalAgentSettings(connection, executable))

    def agent_catalog(self, connection, executable="", include_models=True):
        return local_agent_catalog(
            LocalAgentSettings(connection, executable), include_models=include_models
        )

    def configure_models(
        self, selected_model, source="huggingface", directory=None, model_file=None, device=None
    ):
        with self._commands:
            if self._closing:
                raise RuntimeError("应用正在退出")
            if self.active:
                raise RuntimeError("请先停止转写，再切换模型、推理设备或目录")
            selected_device = (
                device
                if device is not None
                else getattr(self.runtime, "device", self.models.settings.device)
            )
            settings = ModelSettings(selected_model, source, directory, model_file, selected_device)
            self.models.configure(settings)
            if hasattr(self.runtime, "configure_models"):
                self.runtime.configure_models(settings)
            inventory = self.model_inventory()
            self._emit("models.configured", {"device": inventory["settings"]["device"]})
            return inventory

    def _cancel_idle_unload(self):
        # Caller holds _lock. Identity also invalidates a timer already waiting on _commands.
        if self._idle_timer is not None:
            self._idle_timer.cancel()
            self._idle_timer = None

    def _arm_idle_unload(self):
        # Called only after the runner has drained and released every model user.
        self._cancel_idle_unload()
        if self._closing:
            return
        timer = threading.Timer(self._idle_unload_seconds, lambda: self._idle_unload(timer))
        timer.name = "desktop-model-idle-unload"
        timer.daemon = True
        self._idle_timer = timer
        timer.start()

    def _close_runtime(self):
        # All service model ownership changes hold _commands; never hold _lock during close.
        if not self._runtime_unloaded:
            close = getattr(self.runtime, "close", None)
            if close is not None:
                close()
            self._runtime_unloaded = True

    def _idle_unload(self, timer):
        with self._commands:
            with self._lock:
                if timer is not self._idle_timer or self.active or self._closing:
                    return
                self._idle_timer = None
            try:
                self._close_runtime()
            except Exception:
                logger.exception("idle model unload failed")

    def download_models(self):
        with self._commands:
            return self.models.start()

    def _emit(self, name, payload):
        with self._lock:
            self._sequence += 1
            event = ServiceEvent(self._sequence, self.session_id, name, payload)
            try:
                self.observer(event)
            except Exception:  # noqa: BLE001 - observers cannot stop a recognition session
                logger.error("Service observer failed")

    def _state(self, value):
        with self._lock:
            self.state = value
            self._emit("state", {"state": value, "mode": self.mode, "active": self.active})

    def _error(self, error):
        message = str(error)
        for profile in self.settings.api_profiles:
            if profile.api_key:
                message = message.replace(profile.api_key, "[redacted]")
        return message

    def snapshot(self):
        with self._lock:
            return {
                "sequence": self._sequence,
                "session_id": self.session_id,
                "state": self.state,
                "mode": self.mode,
                "active": self.active,
                "audio_source": self.audio_source(),
                "summary_busy": bool(self.worker and self.worker.busy),
                "summary_state": self.summary_state,
                "meeting": self._meeting(),
                "captions": [asdict(item) for item in self.history.confirmed],
                "pending": asdict(self.history.pending) if self.history.pending else None,
                "translation_units": [asdict(item) for item in self.translation_units.values()],
                "translations": [asdict(item) for item in self.translations.values()],
                "translation_state": self.translation_state,
            }

    def audio_source(self):
        return {
            "source": self.source,
            "requested_source": self.requested_source,
            "switching": self.requested_source is not None,
        }

    def set_source(self, source, *, session_id=None):
        """Change capture inputs in-place; completion arrives as a session.source event."""
        InputSelection(source=source)
        with self._commands, self._lock:
            if session_id is not None and session_id != self.session_id:
                raise RuntimeError("会议已切换，请重新选择音源")
            if (
                not self.active
                or self.mode != "meeting"
                or self.state != "recording"
                or self._stop.is_set()
                or self._runner is None
            ):
                raise RuntimeError("只能在会议录音过程中切换音源")
            if self.requested_source is not None:
                raise RuntimeError("正在切换音源，请等待完成")
            if source == self.source:
                return self.audio_source()
            result = self._runner.set_source(source)
            self.requested_source = source
            current_session = self.session_id
            self._emit("session.source", self.audio_source())

            def completed(future):
                with self._lock:
                    if current_session != self.session_id:
                        return
                    error = ""
                    try:
                        self.source = future.result()
                    except Exception as exc:  # noqa: BLE001 - isolate asynchronous device failures
                        error = self._error(exc)
                    self.requested_source = None
                    self._emit("session.source", {**self.audio_source(), "error": error})

            result.add_done_callback(completed)
            return self.audio_source()

    def _meeting(self):
        if self.store is None:
            return None
        return {
            "directory": str(self.store.directory),
            "metadata": self.store.metadata,
            "entries": [asdict(item) for item in self.store.entries()],
            "summaries": [asdict(item) for item in self.store.summaries()],
            "summary_errors": self.store.summary_errors(),
            "export_error": self.store.export_error,
            "recording_path": self._recording_info(),
        }

    def list_meetings(self):
        return list_meetings(self.root / "data/meetings")

    def note_call(self, action, **params):
        methods = {
            "tree": self.notes.tree,
            "groups": self.notes.groups,
            "group.create": self.notes.create_group,
            "group.rename": self.notes.rename_group,
            "group.delete": self.notes.delete_group,
            "meeting_group": self.notes.meeting_group,
            "list": self.notes.list,
            "create": self.notes.create,
            "update": self.notes.update,
            "delete": self.notes.delete,
            "from_chat": self.notes.from_chat,
        }
        if action not in methods:
            raise ValueError("不支持的笔记操作")
        with self._commands:
            result = methods[action](**params)
            if action not in {"groups", "list", "tree"}:
                self._emit("notes.changed", {"action": action})
            return result

    def devices(self):
        from livecaptions_audio import list_devices

        return list_devices()

    def start(self, mode="meeting", *, title="", selection=None, file=None):
        if mode not in {"meeting", "captions", "file"}:
            raise ValueError("不支持的任务类型")
        selection = selection or InputSelection(source="both" if mode == "meeting" else "system")
        if mode == "file":
            file = Path(file).resolve()
            if not file.is_file() or file.suffix.lower() not in {".wav", ".flac"}:
                raise ValueError("请选择 WAV 或 FLAC 录音")
        elif file is not None:
            raise ValueError("文件输入须使用 file 任务类型")
        with self._commands:
            if self._closing:
                raise RuntimeError("应用正在退出")
            self._retire()
            with self._lock:
                self._cancel_idle_unload()
                self._runtime_unloaded = False
            self.mode, self.session_id = mode, uuid4().hex
            self.source, self.requested_source = selection.source, None
            self._source_language = selection.language
            if self.translation_worker:
                self.translation_worker.configure(
                    self.translation_worker.translator, self.caption_settings.target_language
                )
            if mode != "captions":
                self.store = MeetingStore.create(self.root / "data/meetings", title)
                self._emit("meeting.loaded", self._meeting())
            self._recording = (
                self._new_recording()
                if mode == "meeting" and self.settings.recording_retention != "none"
                else None
            )
            self.history = CaptionHistory()
            self.translation_units.clear()
            self._pending_unit_keys.clear()
            self.translations.clear()
            self.translation_state = ""
            self._emit("captions.reset", None)
            self._emit("captions", {"confirmed": [], "pending": None})
            self._stop.clear()
            self._cancel.clear()
            self.active = True
            self._state("preparing")
            self._emit("session.source", self.audio_source())
            self._thread = threading.Thread(
                target=self._run,
                args=(selection, file),
                name="desktop-transcription",
                daemon=True,
            )
            try:
                self._thread.start()
            except Exception:
                self._thread = None
                try:
                    if self.store:
                        self.store.set_status("error", ended=True)
                finally:
                    self._release_session(True)
                raise
            return {"session_id": self.session_id}

    def _ingest(self, batch):
        with self._lock:
            export_error = self.store.export_error if self.store else ""
            for event in batch:
                if self.store and event.sentence is not None:
                    item = event.sentence
                    entry = self.store.append(
                        f"live:{item.id}",
                        item.start_seconds,
                        item.end_seconds,
                        item.text,
                    )
                    if entry:
                        self._emit("transcript", asdict(entry))
            if self.store and self.store.export_error != export_error:
                self._emit("summary.export", self.store.export_error)
            self._project_captions(batch)

    def _run(self, selection, file):
        trace = StartupTrace(
            self.root / "data/desktop/startup.jsonl",
            lambda value: self._emit("progress", value.to_dict()),
        )
        self.runtime.on_progress = trace.emit
        error = None
        started = monotonic()
        # Diagnostics only: modes, devices, durations and error codes, never meeting text.
        logger.info(
            "session started mode=%s source=%s language=%s",
            self.mode,
            "file" if file is not None else selection.source,
            selection.language,
        )

        def ready(state):
            if state == "recording":
                trace.finish()
                if self.store:
                    self.store.set_status("recording")
                    if self.settings.automatic_summary:
                        try:
                            self._ensure_worker(automatic=True)
                        except Exception:  # noqa: BLE001 - summary failures must not stop transcription
                            self._summary_update("error", "总结启动失败，请检查设置后重试。")
            self._state(state)

        try:
            if file is None:
                runner = (
                    self.runtime.runner(selection, recording=self._recording)
                    if self._recording is not None
                    else self.runtime.runner(selection)
                )
                with self._lock:
                    self._runner = runner
                runner.run(
                    selection.language,
                    self._stop,
                    self._cancel,
                    self._ingest,
                    ready,
                    on_progress=trace.emit,
                    # Non-fatal: recording continues after skipping audio it could not keep up with.
                    on_warning=lambda message: self._emit("error", message),
                )
            else:
                recognizer = self.runtime.recognizer()
                recognizer.prepare(on_progress=trace.emit)
                if not self._stop.is_set():
                    ready("recording")

                    def segment(value):
                        item = value.segment
                        with self._lock:
                            entry = self.store.append(
                                f"file:{item.id}",
                                item.start_seconds,
                                item.end_seconds,
                                item.text,
                            )
                            if entry:
                                self._emit("transcript", asdict(entry))
                            self._project_captions(
                                [StreamEvent("final", segment=item)]
                                + [
                                    StreamEvent("sentence", sentence=part)
                                    for part in value.semantic_sections
                                ]
                            )
                            self._emit(
                                "file.progress",
                                {
                                    "processed_seconds": value.processed_seconds,
                                    "chunks_completed": value.chunks_completed,
                                },
                            )

                    result = recognizer.transcribe_file(
                        file,
                        selection.language,
                        on_segment=segment,
                        cancel=self._stop,
                    )
                    self._project_captions(
                        [
                            StreamEvent("sentence", sentence=part)
                            for part in result.semantic_sections
                        ]
                    )
        except Exception as exc:  # noqa: BLE001 - isolate model/device adapter failures
            if getattr(exc, "code", None) != "cancelled":
                error = self._error(exc)
                logger.warning(
                    "session failed mode=%s code=%s type=%s after=%.1fs message=%s",
                    self.mode,
                    getattr(exc, "code", "unknown"),
                    type(exc).__name__,
                    monotonic() - started,
                    error,
                )
                self._emit("error", error)
        finally:
            trace.finish("failed" if error else "completed")
            try:
                logger.info(
                    "session ended mode=%s result=%s after=%.1fs entries=%d",
                    self.mode,
                    "error" if error else ("cancelled" if self._cancel.is_set() else "completed"),
                    monotonic() - started,
                    self.store.last_entry if self.store else 0,
                )
            except Exception:
                logger.exception("session end diagnostics failed")
            try:
                if self.store:
                    self.store.set_status("error" if error else "ended", ended=True)
                    self._emit("summary.export", self.store.export_error)
                    # Explicitly disabled automatic mode must remain manual at the end.
                    if self.worker or self.settings.automatic_summary:
                        try:
                            # The final summary drains on its own thread. The session is released
                            # now, so a slow model never holds up the next meeting or exit.
                            self._ensure_worker().close(drain=self.settings.automatic_summary)
                        except Exception:  # noqa: BLE001 - summary failures must not stop transcription
                            self._summary_update("error", "总结启动失败，请检查设置后重试。")
            except Exception as exc:  # noqa: BLE001 - always release session ownership
                error = self._error(exc)
                self._emit("error", error)
            finally:
                self._release_session(bool(error))

    def _release_session(self, failed):
        with self._commands:
            try:
                self.runtime.on_progress = None
                recording, self._recording = self._recording, None
                if recording is not None and not (
                    isinstance(recording, SessionRecording) and recording.capture_active()
                ):
                    recording.finish()
                    self._finish_recording_retention()
                    self._emit_recording()
            except Exception:  # noqa: BLE001 - always release session ownership
                self._emit("error", "录音收尾失败，请检查会议目录权限和磁盘空间。")
            finally:
                with self._lock:
                    self._runner = None
                    self.requested_source = None
                    self.active = False
                    self._state("error" if failed else "ended")
                    try:
                        self._arm_idle_unload()
                    except Exception:  # noqa: BLE001 - timer failures cannot suppress finished
                        self._emit("error", "无法启动空闲卸载计时器。")
                    self._emit("finished", None)

    @contextmanager
    def meeting_command(self, meeting_id):
        with self._commands:
            self._require_chat_meeting(meeting_id)
            yield

    def stop(self, *, cancel=False, session_id=None):
        if session_id is not None:
            with self._commands:
                if session_id != self.session_id:
                    raise ValueError("会话已切换，请重新操作")
                return self.stop(cancel=cancel)
        if cancel:
            self._cancel.set()
        self._stop.set()
        runner = self._runner
        if runner is not None and (request_stop := getattr(runner, "request_stop", None)):
            request_stop()
        # Check and transition under the lock that ends a session, so a session that has just
        # ended is never reported as draining again.
        with self._lock:
            if self.active and self.state not in {"draining", "ended", "error"}:
                self._state("draining")

    def wait(self, timeout=None):
        if self._thread:
            self._thread.join(timeout)
        return not self.active

    def open_meeting(self, directory):
        directory = Path(directory).resolve()
        if directory.parent != (self.root / "data/meetings").resolve():
            raise ValueError("会议记录不在当前项目的记录目录中")
        if not (directory / "meeting.sqlite3").is_file():
            raise ValueError("会议记录不存在")
        with self._commands:
            if self.active:
                raise RuntimeError("请先结束当前任务")
            candidate = MeetingStore(directory)
            try:
                if not candidate.metadata.get("id"):
                    raise ValueError("会议记录缺少标识")
                candidate.retry_export()
                self._retire()
                resumed = self._resume_background(str(directory))
            except Exception:
                candidate.close()
                raise
            # A resumed summary reports progress under this lock, so holding it until the
            # snapshot is published keeps a newer summary event from arriving before it.
            with self._lock:
                if resumed:
                    candidate.close()
                    self.worker, self.store = resumed
                    if self.worker.pending:
                        self.summary_state = "正在总结…"
                else:
                    self.store = candidate
                # One read serves both the event and the response; both are only serialized.
                meeting = self._meeting()
                self._emit("meeting.loaded", meeting)
                if resumed and resumed[0].pending:
                    self._emit("summary.busy", True)
            return meeting

    def delete_meeting(self, directory):
        with self._commands:
            root = self.root / "data/meetings"
            metadata = meeting_for_deletion(root, directory)
            current = bool(
                self.store and self.store.directory.resolve() == Path(metadata["directory"])
            )
            if current and self.worker and self.worker.running and self.worker.pending:
                raise RuntimeError("该会议正在总结，请等总结完成后再删除")
            self._release_background(str(Path(metadata["directory"]).resolve()))
            if current:
                self._retire()
            self.chat.forget(metadata["id"], metadata["directory"])
            try:
                deleted = delete_meeting(root, metadata["directory"])
            except OSError:
                if current and Path(metadata["directory"], "meeting.sqlite3").is_file():
                    self.store = MeetingStore(Path(metadata["directory"]))
                    self._emit("meeting.loaded", self._meeting())
                raise RuntimeError("删除失败，请关闭占用会议文件的程序后重试") from None
            if current:
                self.summary_state = ""
                self.mode = "idle"
                self.session_id = None
                self._state("idle")
            self._emit("meeting.deleted", {**deleted, "current": current})
            return {**deleted, "current": current}

    def rename_meeting(self, title):
        with self._commands:
            if self.store is None:
                raise ValueError("请先打开会议")
            metadata = self.store.rename(title)
            self._emit("meeting.renamed", metadata)
            self._emit("summary.export", self.store.export_error)
            return metadata

    def meeting_content(self, kind="all"):
        with self._commands:
            if self.store is None:
                raise ValueError("请先打开会议")
            return {"text": self.store.content(kind)}

    def close(self):
        # The protocol's shutdown and the process exit both close; only the first one waits.
        with self._commands:
            if self._closed:
                return
            closing = self._closing
            self._closing = True
            with self._lock:
                self._cancel_idle_unload()
        if closing:
            self._close_done.wait()
            return
        try:
            self._finish_close()
        finally:
            self._close_done.set()

    def _finish_close(self):
        self.stop()
        self.models.close()
        self.chat.close()
        self.wait()
        with self._commands:
            self._retire()
        with self._lock:
            draining = [worker for worker, _ in self._background.values()]
        # Exit waits only briefly. A summary still waiting on its model is abandoned without
        # moving its checkpoint, so it resumes from the same place next time.
        deadline = monotonic() + SHUTDOWN_SUMMARY_SECONDS
        for worker in draining:
            worker.close(drain=False)
        for worker in draining:
            worker.wait(max(0.0, deadline - monotonic()))
            if worker.running:
                worker.abandon()
        if self.translation_worker:
            self.translation_worker.close()
        with self._commands:
            self._close_runtime()
            self._closed = True
