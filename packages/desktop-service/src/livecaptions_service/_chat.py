from dataclasses import replace

from livecaptions_meetings import AGENT_PROMPT, COMPACTION_PROMPT, MeetingAgent, chat_context_usage
from livecaptions_meetings.chat import build_chat_messages, chat_question


class ChatMixin:
    def chat_messages(self):
        with self._commands:
            if self.store is None:
                return {"meeting_id": None, "messages": []}
            return self.chat.snapshot(self.store.directory, self.store.metadata["id"])

    def _chat_client(self, prompt=AGENT_PROMPT):
        selected = self.settings.chat_api_profile or self.settings.selected_api_profile
        profile = next((p for p in self.settings.api_profiles if p.id == selected), None)
        if profile is None:
            raise ValueError("聊天 API 已被删除，请重新选择")
        settings = replace(
            replace(profile, model=self.settings.chat_model or profile.model).summary_settings(
                prompt
            ),
            reasoning_effort=self.settings.chat_reasoning_effort,
        )
        return selected, self.chat_client_factory(settings)

    def send_chat(self, question):
        with self._commands:
            if self.store is None:
                raise ValueError("请先打开或开始会议")
            selected, client = self._chat_client()
            reference = self.store.reference_snapshot()
            agent = MeetingAgent(
                reference, client, context_tokens=self.settings.chat_context_tokens
            )
            result = self.chat.send(
                self.store.directory,
                {
                    "meeting_id": reference.meeting_id,
                    "through_entry": reference.through_entry,
                    "content": reference.overview(),
                },
                question,
                client,
                context_tokens=self.settings.chat_context_tokens,
                answer_stream=agent.answer,
                system_prompt=AGENT_PROMPT,
                tool_tokens=2048,
                input_usage=agent.input_usage,
                reference=reference,
            )
            self._pin_chat_profile(selected)
            return result

    def _pin_chat_profile(self, selected):
        if self.settings.chat_api_profile is not None:
            return
        settings = replace(self.settings, chat_api_profile=selected)
        try:
            self._save_settings(settings)
        except (OSError, ValueError, RuntimeError):
            self.settings = settings
            self._emit("error", "问答请求已受理，默认问答配置未能保存，本次会话仍使用当前配置。")

    def chat_usage(self, question=""):
        with self._commands:
            meeting_id = self.store.metadata["id"] if self.store else None
            reference = self.store.reference_snapshot() if self.store else None
            context = reference.overview() if reference else ""
            history = self.chat.list(self.store.directory) if self.store else []
            memory = self.chat.context(self.store.directory) if self.store else None
            usage = chat_context_usage(
                context,
                history,
                question,
                context_tokens=self.settings.chat_context_tokens,
                memory=memory,
                system_prompt=AGENT_PROMPT,
                tool_tokens=2048,
            )
            if reference:
                messages = build_chat_messages(
                    context, history, chat_question(history, question), memory=memory
                )
                plan = MeetingAgent(
                    reference, None, context_tokens=self.settings.chat_context_tokens
                ).input_usage(messages)
                if not plan["retrieval_mode"]:
                    usage["meeting_tokens"] += plan["estimated_tokens"] - usage["estimated_tokens"]
                usage.update(plan)
                usage["total_tokens"] = (
                    usage["estimated_tokens"] + usage["reserved_tokens"] + usage["tool_tokens"]
                )
                usage["over_budget"] = usage["total_tokens"] > usage["context_tokens"]
            return {
                "meeting_id": meeting_id,
                "source_tokens": reference.source_tokens if reference else 0,
                "retrieval_mode": True,
                **usage,
            }

    def _require_chat_meeting(self, meeting_id):
        if self.store is None or self.store.metadata["id"] != meeting_id:
            raise ValueError("当前会议已切换，请重新操作")

    def compress_chat(self, meeting_id):
        with self._commands:
            self._require_chat_meeting(meeting_id)
            selected, client = self._chat_client(COMPACTION_PROMPT)
            result = self.chat.compress(
                self.store.directory,
                meeting_id,
                client,
                context_tokens=self.settings.chat_context_tokens,
            )
            self._pin_chat_profile(selected)
            return result

    def configure_chat_context(self, meeting_id, *, reset=False):
        with self._commands:
            self._require_chat_meeting(meeting_id)
            return self.chat.configure_context(
                self.store.directory,
                meeting_id,
                reset=reset,
            )

    def cancel_chat(self, request_id=None, *, meeting_id=None):
        with self._commands:
            if meeting_id is not None:
                return self.chat.cancel(meeting_id, request_id)
            return bool(self.store and self.chat.cancel(self.store.metadata["id"], request_id))

    def configure_chat(
        self, api_profile_id=None, context_tokens=None, *, model=None, reasoning_effort=None
    ):
        with self._commands:
            current = self.settings.chat_api_profile or self.settings.selected_api_profile
            api_profile_id = api_profile_id or current
            if not any(p.id == api_profile_id for p in self.settings.api_profiles):
                raise ValueError("请选择已有的聊天 API 配置")
            changes = {"chat_api_profile": api_profile_id}
            if context_tokens is not None:
                changes["chat_context_tokens"] = context_tokens
            if model is not None:
                if not isinstance(model, str):
                    raise ValueError("问答模型名称无效")
                changes["chat_model"] = model.strip()
            elif api_profile_id != current:
                changes["chat_model"] = ""
            if reasoning_effort is not None:
                changes["chat_reasoning_effort"] = reasoning_effort
            self._save_settings(replace(self.settings, **changes))
