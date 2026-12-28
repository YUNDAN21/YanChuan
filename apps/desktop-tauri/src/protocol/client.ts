import { invoke } from '../bridge';
import type { BackendSubscription } from './events';
import type {
  VoiceRecording, VoiceSelection, VoiceEnrollment, VoiceAnalysis,
  ApiProfile, AudioSource, AudioSourceState, CaptionPresentation, CaptionSettings, CaptionState, CaptionVisibility,
  ChatContextState, ChatContextUsage, ChatConversation, Configuration, DeletedMeeting, DeviceInfo,
  ExportStatus, Hello, InputSelection, MeetingContent, MeetingData, MeetingItem, MeetingMetadata,
  ModelDownload, ModelInventory, ModelPreferences, NoteEntry, NoteGroup, ProfileModelCatalog,
  PromptTemplate, RecordingRetentionPreview, Snapshot, SpeakerEdit, Speakers, StartupInfo, Theme, TextEdit, TextReview, EditedText,
} from './types';

type Method<Params, Result> = { params: Params; result: Result };
type NoParams = Record<string, never>;
type Retention = { mode: Configuration['recording_retention']; count?: number };

export interface Term { alias: string; standard: string }
export interface Lexicon { enabled: boolean; hints: boolean; guarded?: boolean; entries: Term[] }
export interface LexiconGroup { name: string; entries: Term[] }
export interface LexiconBook { revision: number; universal: Lexicon; groups: LexiconGroup[]; active_group: string | null; cues?: string[] }
export interface TextCorrection { start_seconds: number; unprompted?: string; suggestion?: string; original: string; text: string }

export interface BackendMethods {
  'lexicon.book': Method<NoParams, LexiconBook>;
  'lexicon.saveBook': Method<{ book: LexiconBook }, LexiconBook>;
  'lexicon.get': Method<NoParams, Lexicon>;
  'lexicon.save': Method<{ lexicon: Lexicon }, boolean>;
  'lexicon.review': Method<{ meeting_id?: string }, TextCorrection[]>;
  'appearance.set': Method<{ mode: Theme }, boolean>;
  'captions.configure': Method<CaptionSettings, boolean>;
  'captions.watch': Method<{ enabled: boolean }, boolean>;
  'chat.cancel': Method<{ meeting_id: string; request_id: string }, boolean>;
  'chat.compress': Method<{ meeting_id: string }, { meeting_id: string; request_id: string }>;
  'chat.configure': Method<{
    api_profile_id?: string | null; context_tokens?: number | null;
    model?: string | null; reasoning_effort?: string | null;
  }, boolean>;
  'chat.context.reset': Method<{ meeting_id: string }, ChatContextState>;
  'chat.list': Method<NoParams, ChatConversation>;
  'chat.send': Method<{ meeting_id: string; question: string }, { request_id: string; meeting_id: string; estimated_tokens: number }>;
  'chat.usage': Method<{ question?: string }, ChatContextUsage>;
  'configuration.get': Method<NoParams, Configuration>;
  'devices.list': Method<NoParams, DeviceInfo[]>;
  'meetings.content': Method<{ meeting_id: string; kind?: 'all' | 'transcript' | 'summaries' }, MeetingContent>;
  'meetings.delete': Method<{ directory: string }, DeletedMeeting>;
  'meetings.export': Method<{ meeting_id?: string }, ExportStatus>;
  'meetings.list': Method<NoParams, MeetingItem[]>;
  'meetings.open': Method<{ directory: string; event_only?: boolean }, MeetingData | Pick<MeetingData, 'directory' | 'metadata'>>;
  'meetings.rename': Method<{ meeting_id: string; title: string }, MeetingMetadata>;
  'models.cancel': Method<{target: 'recognition' | 'speakers'; generation: number}, boolean>;
  'models.configure': Method<Omit<ModelPreferences, 'device' | 'source'> & { device?: string; source?: string; require_ready?: boolean }, ModelInventory>;
  'models.download': Method<NoParams | ModelPreferences, ModelDownload>;
  'models.list': Method<NoParams, ModelInventory>;
  'notes.create': Method<{ group_id: string; title?: string; content?: string }, NoteEntry>;
  'notes.delete': Method<{ note_id: string }, boolean>;
  'notes.from_chat': Method<{ meeting_id: string; request_id: string }, NoteEntry>;
  'notes.group.create': Method<{ title: string }, NoteGroup>;
  'notes.group.delete': Method<{ group_id: string }, boolean>;
  'notes.group.rename': Method<{ group_id: string; title: string }, NoteGroup>;
  'notes.tree': Method<NoParams, {group: Pick<NoteGroup, 'id'|'title'>; notes: Pick<NoteEntry, 'id'|'title'>[]}[]>;
  'notes.groups': Method<NoParams, NoteGroup[]>;
  'notes.list': Method<{ group_id: string }, NoteEntry[]>;
  'notes.meeting_group': Method<{ meeting_id: string }, NoteGroup>;
  'notes.update': Method<{ note_id: string; title: string; content: string }, NoteEntry>;
  'profiles.agent_catalog': Method<{ connection: string; executable?: string; include_models?: boolean }, ProfileModelCatalog>;
  'profiles.models': Method<{ base_url: string; api_key?: string; protocol?: string }, string[]>;
  'profiles.save': Method<{ profiles: ApiProfile[]; selected_id: string }, boolean>;
  'recordings.configure': Method<Retention & { confirmation?: string | null; kbps?: Configuration['recording_kbps'] }, Configuration>;
  'recordings.preview': Method<Retention, RecordingRetentionPreview>;
  'schedule.set': Method<{ minutes: number; automatic: boolean }, boolean>;
  'session.source': Method<{ source: AudioSource; session_id: string | null }, AudioSourceState>;
  'transcript.segments': Method<{ meeting_id: string; entry_id?: number; edit?: import('./types').SegmentEdit }, import('./types').SegmentInfo>;
  'transcript.review': Method<{ meeting_id: string; entry_id: number }, TextReview>;
  'transcript.edit': Method<{ meeting_id: string; edit: TextEdit }, EditedText>;
  'voiceprints.download': Method<{revision:number},boolean>;
  'voiceprints.list': Method<NoParams, import('./types').VoiceLibrary>;
  'voiceprints.configure': Method<{revision:number;enabled:boolean;models:string},boolean>;
  'voiceprints.rename': Method<{revision:number;person:string;name:string},boolean>;
  'voiceprints.forget': Method<{revision:number;person:string},boolean>;
  'voiceprints.undo': Method<{revision:number},boolean>;
  'voiceprints.clip': Method<{meeting_id:string;generation:number;id:number},number[]>;
  'voiceprints.recordings': Method<NoParams, VoiceRecording[]>;
  'voiceprints.excerpts': Method<{meeting_id: string; auto?: boolean; refresh?: boolean}, VoiceSelection>;
  'voiceprints.recommendations': Method<{token: string; cancel?: boolean}, VoiceAnalysis>;
  'voiceprints.preview': Method<{token: string; id: number}, number[]>;
  'voiceprints.release': Method<{token: string}, boolean>;
  'voiceprints.add': Method<VoiceEnrollment, boolean>;
  'voiceprints.enroll': Method<{meeting_id:string;generation:number;revision:number;group:number;ids:number[];name:string},boolean>;
  'speakers.correct': Method<{meeting_id:string;revision:number;entry_id:number;scope:'entry'|'reset'|'group'|'undo_group'|'rename'|'move'|'merge';name:string;identity?:string;target_group?:number;anchor?:number},Speakers>;
  'speakers.analyze': Method<{meeting_id:string;restore?:boolean},boolean>;
  'speakers.cancel': Method<{meeting_id:string;generation:number},boolean>;
  'speakers.update': Method<{ meeting_id: string; settings: SpeakerEdit }, Speakers>;
  'session.start': Method<{ participants?: string[]; mode?: 'meeting' | 'file' | 'captions'; title?: string; resume?: { meeting_id: string; committed_chunks: number }; file?: string | null; selection?: InputSelection }, { session_id: string }>;
  'session.stop': Method<{ session_id: string | null; cancel?: boolean }, boolean>;
  snapshot: Method<NoParams, Snapshot>;
  'subtitle.split': Method<{ text: string; width: number; glyph_widths?: Record<string, number> }, string[]>;
  'summary.request': Method<{ meeting_id?: string }, boolean>;
  'templates.defaults': Method<NoParams, PromptTemplate[]>;
  'templates.save': Method<{ templates: PromptTemplate[]; selected_id: string }, boolean>;
  'window.configure': Method<{ close_to_tray: boolean }, boolean>;
}

export type BackendMethod = keyof BackendMethods;
export type BackendParams<M extends BackendMethod> = BackendMethods[M]['params'];
export type BackendResult<M extends BackendMethod> = BackendMethods[M]['result'];

export function backend_call<M extends BackendMethod>(
  method: M, ...[params]: {} extends BackendParams<M> ? [params?: BackendParams<M>] : [params: BackendParams<M>]
): Promise<BackendResult<M>> {
  return invoke('backend_call', { method, params: params ?? {} });
}

export const backend_subscribe = () => invoke<BackendSubscription>('backend_subscribe');
export const backend_connect = (args: { reconnect: boolean }) => invoke<Hello>('backend_connect', args);
export const startup_info = () => invoke<StartupInfo>('startup_info');
export const startup_stage = (args: { name: string }) => invoke<null>('startup_stage', args);
export const ui_diagnostic = (args: { kind: string; stack: string }) => invoke<null>('ui_diagnostic', args);
export const set_theme = (args: { mode: Theme }) => invoke<null>('set_theme', args);
export const captions_open = () => invoke<null>('captions_open');
export const captions_close = () => invoke<null>('captions_close');
export const captions_set_watch = (args: { enabled: boolean }) => invoke<null>('captions_set_watch', args);
export const captions_visibility = () => invoke<CaptionVisibility>('captions_visibility');
export const captions_status = (args: { status: string }) => invoke<null>('captions_status', args);
export const captions_ready = (args: { epoch: number }) => invoke<null>('captions_ready', args);
export const captions_state = () => invoke<CaptionState | null>('captions_state');
export const publishCaption = (value: CaptionState & { captionEpoch: number; captionRevision: number }) => invoke<null>('captions_state', { value });
export const captions_resize = (args: { expanded: boolean; history?: boolean; epoch?: number }) => invoke<null>('captions_resize', args);
export const captions_presentation = () => invoke<CaptionPresentation | { ready?: false }>('captions_presentation');
export const reportCaption = (value: CaptionPresentation) => invoke<null>('captions_presentation', { value });
export const export_text = (options: { title: string; text: string; format: 'md' | 'txt' }) =>
  invoke<boolean>('export_text', options);
export const lexicon_export = (text: string, format: 'txt' | 'tsv' | 'json' = 'txt') =>
  invoke<boolean>('lexicon_export', { text, format });
export const recording_open = () => invoke<string | null>('recording_open');
export const verification_report = (args: { value: Record<string, unknown> }) => invoke<null>('verification_report', args);
export const verification_clipboard = (args: { text: string }) => invoke<string | null>('verification_clipboard', args);
export const hide_to_tray = () => invoke<null>('hide_to_tray');
export const app_exit = () => invoke<null>('app_exit');

export const clipboard_write = (args: { text: string }) => invoke<null>('clipboard_write', args);
export const open_directory = (args: { path: string }) => invoke<null>('open_directory', args);
export const reveal_file = (args: { path: string }) => invoke<null>('reveal_file', args);
export const open_backend_log = () => invoke<null>('open_backend_log');
export const pick_folder = () => invoke<string | null>('pick_folder');
export const pick_model_file = () => invoke<string | null>('pick_model_file');
