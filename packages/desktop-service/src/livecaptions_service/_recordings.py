"""Compose meeting recording APIs; the frontend only previews and confirms the result."""

import sqlite3
from dataclasses import replace
from uuid import uuid4

from livecaptions_meetings.recordings import (
    MeetingRecording,
    apply_recording_retention,
    plan_recording_retention,
    recording_files,
    recording_path,
    repair_recording,
    validate_retention,
)


class SessionRecording(MeetingRecording):
    """Leave the final WAV header to the capture thread while it drains."""

    capture_thread = None
    capture_done = None

    def capture_active(self):
        # WASAPI signals completion before the thread itself exits. A normal
        # stop must still run retention during this short interval.
        return (
            self.capture_thread is not None
            and self.capture_thread.is_alive()
            and not self.capture_done.is_set()
        )


class RecordingMixin:
    def _new_recording(self):
        session_id = self.session_id

        def report(message=None):
            with self._lock:
                if self.session_id != session_id or not self.active:
                    return
                if message is None:
                    self._emit_recording()
                else:
                    self._emit("error", message)

        return SessionRecording(self.store.directory, report, on_available=report)

    def _recording_active_directories(self):
        return [self._recording.path.parent] if self._recording is not None else []

    def _recording_plan(self, mode, count):
        return plan_recording_retention(
            self.root / "data/meetings",
            mode,
            count,
            active_directories=self._recording_active_directories(),
        )

    @staticmethod
    def _recording_plan_key(plan):
        return tuple((str(item.path), item.bytes, item.path.stat().st_mtime_ns) for item in plan)

    def preview_recording_retention(self, mode, count=10):
        with self._commands:
            plan = self._recording_plan(mode, count)
            token = uuid4().hex
            self._recording_preview = (token, mode, count, self._recording_plan_key(plan))
            return {
                "token": token,
                "deletion_count": len(plan),
                "total_bytes": sum(item.bytes for item in plan),
            }

    def configure_recording_retention(self, mode, count=10, *, confirmation=None):
        validate_retention(mode, count)
        with self._commands:
            plan = self._recording_plan(mode, count)
            approved = (confirmation, mode, count, self._recording_plan_key(plan))
            if plan and (confirmation is None or approved != self._recording_preview):
                raise ValueError("录音清理范围已变化，请重新预览并确认删除")
            self._save_settings(
                replace(self.settings, recording_retention=mode, recording_retention_count=count)
            )
            self._recording_preview = None
            apply_recording_retention(
                self.root / "data/meetings",
                mode,
                count,
                active_directories=self._recording_active_directories(),
                confirmed_plan=plan,
            )
            self._emit_recording()
            return self.configuration()

    def _clean_recordings(self):
        apply_recording_retention(
            self.root / "data/meetings",
            self.settings.recording_retention,
            self.settings.recording_retention_count,
            active_directories=self._recording_active_directories(),
        )

    def _finish_recording_retention(self):
        # A change to none protects the current recording. It affects new captures; a later
        # settings preview can explicitly remove this now-completed file.
        if self.settings.recording_retention == "recent":
            self._clean_recordings()

    def _recover_recordings(self):
        try:
            for item in recording_files(self.root / "data/meetings"):
                try:
                    repair_recording(item.path.parent)
                except (OSError, ValueError):
                    self._emit("error", "部分原始录音修复失败，请检查会议目录权限和磁盘空间。")
        except (OSError, ValueError, sqlite3.Error):
            self._emit("error", "部分原始录音修复失败，请检查会议目录权限和磁盘空间。")

    def _recording_info(self):
        path = recording_path(self.store.directory) if self.store else None
        return str(path) if path else None

    def _emit_recording(self):
        if self.store:
            self._emit(
                "meeting.recording",
                {"meeting_id": self.store.metadata["id"], "recording_path": self._recording_info()},
            )
