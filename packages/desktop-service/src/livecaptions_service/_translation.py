from dataclasses import asdict, replace

from livecaptions_translation import TranslationUnit, TranslationWorker

from livecaptions_asr import SubtitleSplitter

from .translation import CaptionSettings


class CaptionTranslationMixin:
    def _project_captions(self, batch):
        with self._lock:
            before = len(self.history.confirmed)
            for event in batch:
                self.history.apply(event)
            pending = self.history.pending
            self._emit(
                "captions",
                {
                    "confirmed": [asdict(item) for item in self.history.confirmed[before:]],
                    "pending": asdict(pending) if pending else None,
                },
            )
            if self.mode in {"captions", "meeting", "file"}:
                self._translate_captions(self.history.confirmed[before:], pending)

    def _translation_update(self, result):
        with self._lock:
            if (
                not self.translation_worker
                or result.generation != self.translation_worker.generation
            ):
                return
            unit = self.translation_units.get(result.key)
            if (
                unit is None
                or unit.text != result.source_text
                or unit.source_language != result.source_language
                or unit.start_seconds != result.start_seconds
                or unit.pending != result.pending
            ):
                return
            if result.target_language != self.caption_settings.target_language:
                return
            result = replace(result, error=self._error(result.error))
            self.translations[result.key] = result
            self.translation_state = result.error or ""
            self._emit("translation", asdict(result))

    def _sync_translation(self):
        settings = self.caption_settings
        profile_id = settings.api_profile_id or self.settings.selected_api_profile
        profile = next((p for p in self.settings.api_profiles if p.id == profile_id), None)
        fingerprint = (
            settings.enabled,
            settings.display_mode != "original",
            settings.target_language,
            profile,
        )
        if fingerprint == self._translation_fingerprint:
            return
        self._translation_fingerprint = fingerprint
        self._translation_available = False
        self.translations.clear()
        if self.translation_worker:
            self.translation_worker.configure(
                self.translation_worker.translator, settings.target_language
            )
        self._emit("translation.reset", None)
        if not settings.enabled or settings.display_mode == "original":
            self.translation_state = ""
            return
        if profile is not None and profile.connection != "http":
            self.translation_state = "请为字幕翻译选择 HTTP API 配置"
            self._emit("translation.status", self.translation_state)
            return
        try:
            if profile is None:
                raise ValueError("翻译 API 配置不存在，请选择其他服务")
            translator = self.translator_factory(profile)
            if self.translation_worker is None:
                self.translation_worker = TranslationWorker(
                    translator, settings.target_language, on_update=self._translation_update
                )
            else:
                self.translation_worker.configure(translator, settings.target_language)
            self.translation_state = ""
            self._translation_available = True
        except ValueError:
            self.translation_state = "请在 API 配置中设置翻译模型和密钥"
            self._emit("translation.status", self.translation_state)
        except (RuntimeError, OSError):
            self._translation_fingerprint = None
            self.translation_state = "翻译启动失败，稍后重试"
            self._emit("translation.status", self.translation_state)

    def _translate_captions(self, confirmed, pending):
        self._sync_translation()
        removed = list(self._pending_unit_keys)
        self._pending_unit_keys.clear()
        for key in removed:
            self.translation_units.pop(key, None)
        units = []
        for entry in list(confirmed) + ([pending] if pending else []):
            for cue in SubtitleSplitter(32).split(entry.text):
                unit = TranslationUnit(
                    f"{entry.key}:{cue.start}",
                    cue.text.strip(),
                    entry.start_seconds,
                    self.history.languages.get(entry.key, self._source_language),
                    entry.pending,
                )
                self.translation_units[unit.key] = unit
                if unit.pending:
                    self._pending_unit_keys.add(unit.key)
                units.append(unit)
        # A revised or confirmed pending cue must not leave its old translation behind.
        for key in removed:
            unit, result = self.translation_units.get(key), self.translations.get(key)
            if result is not None and (
                unit is None
                or unit.text != result.source_text
                or unit.source_language != result.source_language
                or unit.start_seconds != result.start_seconds
                or unit.pending != result.pending
            ):
                del self.translations[key]
        self._emit("translation.units", {"units": [asdict(u) for u in units], "removed": removed})
        if self.translation_worker:
            self.translation_worker.reset_pending([u.key for u in units if u.pending])
            if (
                self.caption_settings.enabled
                and self.caption_settings.display_mode != "original"
                and self._translation_available
                and (self.mode == "captions" or self._captions_watched)
            ):
                for unit in units:
                    self.translation_worker.submit(unit)

    def configure_captions(self, settings):
        settings = (
            settings if isinstance(settings, CaptionSettings) else CaptionSettings(**settings)
        )
        if settings.enabled and settings.display_mode != "original":
            profile_id = settings.api_profile_id or self.settings.selected_api_profile
            profile = next((p for p in self.settings.api_profiles if p.id == profile_id), None)
            if profile is None:
                raise ValueError("翻译 API 配置不存在")
            if profile.connection != "http":
                raise ValueError("请为字幕翻译选择 HTTP API 配置")
            self.translator_factory(profile)
        with self._commands, self._lock:
            settings.save(self.caption_settings_path)
            self.caption_settings = settings
            self._sync_translation()
            self._emit("configuration", self.configuration())
            if (
                self.translation_worker
                and settings.enabled
                and settings.display_mode != "original"
                and (self.mode == "captions" or self._captions_watched)
            ):
                for unit in list(self.translation_units.values())[-8:]:
                    self.translation_worker.submit(unit)

    def watch_captions(self, enabled):
        """Subscribe the floating view; meeting capture alone never requests translations."""
        if not isinstance(enabled, bool):
            raise TypeError("字幕窗口状态须为布尔值")
        with self._commands, self._lock:
            self._captions_watched = enabled
            if not enabled and self.mode != "captions" and self.translation_worker:
                self.translation_worker.configure(
                    self.translation_worker.translator, self.caption_settings.target_language
                )
            if enabled:
                self._sync_translation()
                if self.translation_worker and self._translation_available:
                    for unit in list(self.translation_units.values())[-8:]:
                        self.translation_worker.submit(unit)
            return enabled
