export type Theme = 'light' | 'dark';
export type AudioSource = 'system' | 'microphone' | 'both';
export type Language = 'auto' | 'zh' | 'ja' | 'en';
export type SessionMode = 'idle' | 'meeting' | 'file' | 'captions';

export interface DeviceInfo { id: string; name: string; kind: 'microphone' | 'system' }
export interface TranscriptEntry {
  id: number; source_key: string; start_seconds: number; end_seconds: number; text: string;
}
export interface SummaryEntry {
  id: number; first_entry: number; last_entry: number; start_seconds: number;
  end_seconds: number; text: string; model: string; created_at: string;
}
export interface CaptionEntry { key: string; text: string; start_seconds: number; pending?: boolean }
export interface TranslationUnit extends CaptionEntry { source_language: string; pending: boolean }
export interface TranslationResult {
  key: string; source_text: string; text: string; target_language: string; start_seconds: number;
  pending: boolean; state: string; error: string; generation: number;
}
export interface CaptionSettings {
  enabled: boolean; display_mode: 'original' | 'bilingual' | 'translated';
  target_language: string; api_profile_id?: string | null;
}
export interface FileProgress { processed_ms: number; total_ms: number | null; committed_chunks?: number; eof?: boolean }
export interface MeetingMetadata {
  file_progress?: FileProgress;
  id: string; title: string; started_at: string; ended_at: string | null;
  status: string; summary_cursor: number;
}
export interface MeetingData {
  directory: string; metadata: MeetingMetadata; entries: TranscriptEntry[]; summaries: SummaryEntry[];
  export_error?: string; recording_path?: string | null;
}
export interface MeetingRecordingInfo { meeting_id: string; recording_path: string | null }
export interface RecordingRetentionPreview { token: string; deletion_count: number; total_bytes: number }
export interface DeletedMeeting { id: string; directory: string; title: string; current: boolean }
export interface MeetingItem {
  file_progress?: FileProgress;
  id?: string;
  directory: string; title: string; started_at: string; status: string; ended_at?: string | null;
}
export interface MeetingContent { text: string }
export interface ExportStatus { success: boolean; error: string }

export interface ChatMessage {
  id: number; request_id: string; role: string; text: string; status: string;
  error: string; model: string; created_at: string; through_entry: number;
}
export interface NoteGroup {
  id: string; title: string; meeting_id: string | null; created_at: string;
  updated_at: string; note_count?: number;
}
export interface NoteEntry {
  id: string; group_id: string; title: string; content: string;
  source_request_id: string | null; created_at: string; updated_at: string;
}
export interface ChatContextState {
  summary: string; through_message: number; model: string; updated_at: string;
  status: string; request_id: string; error: string; revision: number;
}
export interface ChatPreview { meeting_id: string; request_id: string; text: string; revision: number }
export interface ChatActivityUpdate { meeting_id: string; request_id: string; activity: string }
export interface ChatConversation {
  meeting_id: string | null; messages: ChatMessage[]; context?: ChatContextState | null;
  activity?: string; activity_request_id?: string; preview?: ChatPreview | null;
}
export interface ChatContextUsage {
  meeting_id: string | null; estimated_tokens: number; reserved_tokens: number;
  total_tokens: number; context_tokens: number; over_budget: boolean; meeting_tokens?: number;
  history_tokens?: number; question_tokens?: number; can_compress?: boolean; compressed?: boolean;
  source_tokens?: number; tool_tokens?: number; retrieval_mode?: boolean;
}
export interface ApiProfile {
  id: string; name: string; base_url: string; model: string; api_key: string;
  protocol: string; connection: string; executable: string;
}
export interface ModelOption { id: string; label: string }
export interface ProfileModelCatalog {
  executable: string; default_model: string; models: ModelOption[]; warning?: string;
}
export interface PromptTemplate { id: string; name: string; prompt: string }
export interface Configuration {
  interval_minutes: number | null; automatic_summary: boolean | null; api_profiles: ApiProfile[];
  selected_api_profile: string; prompt_templates: PromptTemplate[]; selected_prompt_template: string;
  appearance: Theme; close_to_tray: boolean; captions: CaptionSettings;
  chat_api_profile: string | null; chat_context_tokens: number | null; chat_model: string | null;
  chat_reasoning_effort: string | null; recording_retention: 'none' | 'recent' | 'all';
  recording_retention_count: number; recording_directory: string; recording_bytes_per_hour: number;
}
export interface AudioSourceState { source: AudioSource; requested_source?: AudioSource | null; switching?: boolean; error?: string }
export interface Snapshot {
  sequence: number; session_id: string | null; state: string; mode: SessionMode; active: boolean;
  summary_busy: boolean; summary_state: string; meeting: MeetingData | null; captions: CaptionEntry[];
  pending: CaptionEntry | null; translation_units?: TranslationUnit[] | null;
  translations?: TranslationResult[] | null; translation_state?: string;
  audio_source?: AudioSourceState | null;
}
export interface Hello { protocol: number; configuration: Configuration; snapshot: Snapshot }
export interface ModelPreferences { device: string; selected_model: string; source: string; directory?: string | null; model_file?: string | null }
export interface ModelAsset { id: string; name: string; kind: string; ready: boolean; path: string }
export interface ModelDownload { state: string; message: string; current?: number; total?: number }
export interface ModelInventory {
  settings: ModelPreferences; directory: string; assets: ModelAsset[];
  download: ModelDownload; sources?: string[] | null; runtime?: string;
}
export interface InputSelection { source: AudioSource; language: Language; microphone_id?: string | null; system_id?: string | null }
export interface StartupInfo {
  theme: Theme; verify_startup: boolean; verify_exit: boolean; verify_pcm: string | null;
  scene?: 'meeting' | 'captions' | null; accent?: { light: string; dark: string }; version: string;
}
export interface CaptionVisibility { visible: boolean; epoch: number; revision: number }
export interface CaptionState {
  captionEpoch?: number; captionRevision?: number;
  state: string; active: boolean; connected: boolean; mode: SessionMode; status: string; error: string;
  session_id: string | null; audio_source: AudioSourceState; captions: CaptionEntry[];
  pending: CaptionEntry | null; translation_units: TranslationUnit[]; translations: TranslationResult[];
  translation_state: string;
  configuration: { appearance: Theme; captions: CaptionSettings };
  translationProfiles?: Pick<ApiProfile, 'id' | 'name'>[];
  selection?: InputSelection; watching?: boolean;
}
export interface CaptionPresentation {
  ready: boolean; session_id: string | null; active: boolean; connected: boolean;
  caption_count: number; rows: string[]; expanded: boolean; width: number; height: number;
}
