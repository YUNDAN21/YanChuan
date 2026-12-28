import sqlite3
import threading
from dataclasses import asdict, replace

from livecaptions_meetings import SummaryWorker


class SummaryMixin:
    def _retire(self):
        """Release the current meeting; an unfinished summary keeps draining for its own meeting."""
        if self.active:
            raise RuntimeError("请先结束当前任务")
        with self._lock:
            worker, store = self.worker, self.store
            try:
                old_id = store.metadata["id"] if store else None
            except (ValueError, KeyError, sqlite3.Error):
                old_id = None
            self.summary_state = ""
            self.store = self.worker = None
            if not self._closing:
                self.history = type(self.history)()
                self.translation_units.clear()
                self._pending_unit_keys.clear()
                self.translations.clear()
                self.translation_state = ""
                if self.translation_worker:
                    self.translation_worker.configure(
                        self.translation_worker.translator, self.caption_settings.target_language
                    )
                if self.session_id is not None or store is not None:
                    self._emit("captions.cleared", None)
            if old_id and not self._closing:
                self._emit("meeting.cleared", old_id)
        if worker and worker.running:
            worker.close(drain=False)
            if worker.pending:
                self._continue_in_background(worker, store)
                self._emit("summary.busy", False)
                return
            worker.wait()
        if store:
            store.close()

    def _continue_in_background(self, worker, store):
        key = str(store.directory.resolve())
        with self._lock:
            self._background[key] = (worker, store)

        def release():
            worker.wait()
            with self._lock:
                entry = self._background.get(key)
                if entry is None or entry[0] is not worker:
                    return  # reopened or deleted: someone else owns the store now
                # Close before the entry disappears, so a deletion that no longer sees the
                # entry never meets a database handle that is still open.
                store.close()
                del self._background[key]

        threading.Thread(target=release, name="meeting-summary-release", daemon=True).start()

    def _resume_background(self, key):
        """Give a reopened meeting back its own still-running summary and store."""
        with self._lock:
            return self._background.pop(key, None)

    def _release_background(self, key):
        """Close a finished background summary now, e.g. before deleting its files."""
        with self._lock:
            entry = self._background.get(key)
            if entry is None:
                return
            if entry[0].pending:
                raise RuntimeError("该会议正在总结，请等总结完成后再删除")
            del self._background[key]
        worker, store = entry
        worker.wait()
        store.close()

    def _summary_update(self, kind, value):
        if kind == "error":
            self.summary_state = self._error(value)
        elif kind == "summary":
            self.summary_state = "总结已保存"
        elif kind == "busy" and value:
            self.summary_state = "正在总结…"
        self._emit("summary." + kind, asdict(value) if kind == "summary" else value)

    def _ensure_worker(self, *, automatic=False):
        with self._commands:
            return self._create_worker(automatic=automatic)

    def _create_worker(self, *, automatic=False):
        self.store.require_writable()
        if self.worker and self.worker.running:
            return self.worker
        client = self.client_factory(self.settings.summary_settings())
        worker = None

        def update(kind, value):
            # Only the meeting on screen reports progress; a background meeting's summaries
            # are saved to its own records and appear when it is opened again.
            with self._lock:
                if worker is self.worker:
                    self._summary_update(kind, value)

        worker = SummaryWorker(
            self.store,
            client,
            interval_seconds=self.settings.interval_minutes * 60,
            automatic=automatic,
            on_update=update,
        )
        with self._lock:
            self.worker = worker
        try:
            worker.start()
        except Exception:
            with self._lock:
                if self.worker is worker:
                    self.worker = None
            raise
        return worker

    def summarize_now(self):
        with self._commands:
            if self.store is None:
                return False
            return self._ensure_worker().request()

    def export_meeting(self):
        """Retry disk exports without another summary request or checkpoint change."""
        with self._commands:
            if self.store is None:
                raise ValueError("请先打开会议")
            success = self.store.retry_export()
            self._emit("summary.export", self.store.export_error)
            return {"success": success, "error": self.store.export_error}

    def configure_schedule(self, minutes, automatic):
        if isinstance(minutes, bool) or int(minutes) != minutes:
            raise ValueError("总结间隔须为整数分钟")
        with self._commands:
            self._save_settings(
                replace(
                    self.settings, interval_minutes=int(minutes), automatic_summary=bool(automatic)
                )
            )
            if self.worker and self.worker.running:
                self.worker.configure(minutes * 60, automatic and self.active)
            elif automatic and self.active and self.store:
                self._ensure_worker(automatic=True)
