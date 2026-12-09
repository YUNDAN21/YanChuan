from dataclasses import asdict, replace

from livecaptions_meetings import (
    ApiProfile,
    ApiProfileLibrary,
    PromptTemplate,
    PromptTemplateLibrary,
    default_prompt_templates,
)


class SettingsMixin:
    def configuration(self):
        """Local configuration, including credentials, for a trusted settings editor only."""
        with self._lock:
            return {
                **asdict(self.settings),
                "appearance": self.appearance.mode,
                "close_to_tray": self.appearance.close_to_tray,
                "captions": asdict(self.caption_settings),
                "recording_directory": str(self.root / "data/meetings"),
                "recording_bytes_per_hour": 16000 * 2 * 3600 + 44,
            }

    def _save_settings(self, settings, *, require_summary=False):
        client = None
        if require_summary or (self.worker and self.worker.running):
            client = self.client_factory(settings.summary_settings())
        settings.save(self.settings_path)
        self.settings = settings
        if client and self.worker:
            self.worker.set_client(client)
        self._emit("configuration", self.configuration())
        with self._lock:
            self._sync_translation()

    def set_api_profiles(self, profiles, selected_id):
        library = ApiProfileLibrary(
            [item if isinstance(item, ApiProfile) else ApiProfile(**item) for item in profiles],
            selected_id,
        )
        with self._commands:
            self._save_settings(
                replace(
                    self.settings, api_profiles=library.profiles, selected_api_profile=selected_id
                ),
                require_summary=True,
            )

    def select_api_profile(self, profile_id):
        self.set_api_profiles(self.settings.api_profiles, profile_id)

    def set_templates(self, templates, selected_id):
        library = PromptTemplateLibrary(
            [
                item if isinstance(item, PromptTemplate) else PromptTemplate(**item)
                for item in templates
            ],
            selected_id,
        )
        with self._commands:
            self._save_settings(
                replace(
                    self.settings,
                    prompt_templates=library.templates,
                    selected_prompt_template=selected_id,
                )
            )

    def default_templates(self):
        return [asdict(item) for item in default_prompt_templates()]

    def set_appearance(self, mode):
        with self._lock:
            appearance = replace(self.appearance, mode=mode)
            appearance.save(self.appearance_path)
            self.appearance = appearance
            self._emit("appearance", mode)

    def configure_window(self, close_to_tray):
        """Persist a presentation preference; never changes recording lifecycle."""
        with self._lock:
            appearance = replace(self.appearance, close_to_tray=close_to_tray)
            appearance.save(self.appearance_path)
            self.appearance = appearance
            self._emit("configuration", self.configuration())
