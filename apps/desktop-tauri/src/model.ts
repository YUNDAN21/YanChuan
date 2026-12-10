import type { BackendEventEnvelope } from './protocol/events';
import type {
  AudioSourceState, ChatContextState, ChatConversation, ChatMessage, ChatPreview, Configuration, DeviceInfo, Hello,
  MeetingData, MeetingItem, Snapshot, TranslationResult, TranslationUnit,
} from './protocol/types';

export const labels: Record<string, string> = { idle: '就绪 · 本地识别，自动保存', preparing: '正在准备识别模型…', recording: '正在转写', draining: '正在收齐尾句…', ended: '本次转写已结束', error: '转写已停止，请查看提示' };
export interface DesktopSnapshot extends Omit<Snapshot, 'audio_source' | 'translations' | 'translation_units' | 'translation_state'> {
  backendSequence: number;
  connected: boolean;
  connectionReady: boolean;
  status: string;
  preparation?: { text: string; started: number };
  error: string;
  configuration: Configuration;
  meetings: MeetingItem[];
  meetingsReady: boolean;
  devices: DeviceInfo[];
  selectedDevices: { microphone_id: string | null; system_id: string | null };
  sourceSending: boolean;
  audio_source: AudioSourceState;
  translation_units: TranslationUnit[];
  translations: TranslationResult[];
  translation_state: string;
  chat: ChatMessage[];
  chat_activity: string;
  chat_context: ChatContextState;
  chat_preview: ChatPreview | null;
  finishedSession?: string | null;
}

const summaryHint = '只总结新增内容，原始转写自动保存';
const emptyChatContext: ChatContextState = {
  summary: '', through_message: 0, model: '', updated_at: '', status: 'idle', request_id: '', error: '', revision: 0,
};
export const initial: DesktopSnapshot = {
  sequence: 0, backendSequence: 0, session_id: null, state: 'idle', mode: 'idle', active: false,
  connected: false, connectionReady: false, status: '正在连接本地后端…', error: '',
  meeting: null, meetings: [], meetingsReady: false, devices: [],
  selectedDevices: { microphone_id: null, system_id: null }, sourceSending: false,
  captions: [], pending: null, translation_units: [], translations: [], translation_state: '',
  audio_source: { source: 'both' }, summary_busy: false, summary_state: summaryHint,
  configuration: {
    appearance: 'light', captions: { enabled: true, display_mode: 'bilingual', target_language: 'zh' },
    automatic_summary: true, interval_minutes: 5, api_profiles: [], selected_api_profile: 'default',
    prompt_templates: [], selected_prompt_template: 'general', close_to_tray: false, chat_api_profile: null,
    chat_context_tokens: 272000, chat_model: '', chat_reasoning_effort: 'default', recording_retention: 'none',
    recording_retention_count: 10, recording_directory: '', recording_bytes_per_hour: 115200044,
  },
  chat: [], chat_activity: '', chat_context: emptyChatContext, chat_preview: null,
};

export function mergeSnapshot(old: DesktopSnapshot, snapshot: Snapshot): DesktopSnapshot {
  return {
    ...old, ...snapshot,
    sequence: old.sequence, backendSequence: snapshot.sequence,
    audio_source: snapshot.audio_source ?? old.audio_source,
    translation_units: snapshot.translation_units ?? [],
    translations: snapshot.translations ?? [],
    translation_state: snapshot.translation_state ?? '',
    summary_state: snapshot.summary_state || summaryHint,
    preparation: snapshot.state === 'preparing' && snapshot.session_id === old.session_id ? old.preparation : undefined,
  };
}

export function time(seconds = 0) {
  const total = Math.floor(Math.max(0, seconds));
  return [Math.floor(total / 3600) % 24, Math.floor(total / 60) % 60, total % 60].map(value => String(value).padStart(2, '0')).join(':');
}
export function loadMeeting(old: DesktopSnapshot, meeting: MeetingData | null): DesktopSnapshot {
  return { ...old, meeting, chat: [], chat_activity: '', chat_context: emptyChatContext, chat_preview: null, summary_busy: false, summary_state: summaryHint };
}
export function loadHello(old: DesktopSnapshot, hello: Hello): DesktopSnapshot {
  const snapshot = hello.snapshot;
  return {
    ...mergeSnapshot(loadMeeting(old, snapshot.meeting), snapshot), configuration: hello.configuration,
    connected: true, error: '', status: labels[snapshot.state] ?? snapshot.state,
  };
}
function awaitingAnswer(messages: ChatMessage[], requestId: string | undefined) {
  return messages.some(item => item.role === 'assistant' && item.status === 'pending' && item.request_id === requestId);
}
function applyChatPreview(old: DesktopSnapshot, preview: ChatPreview): DesktopSnapshot {
  if (preview.meeting_id !== old.meeting?.metadata.id || !awaitingAnswer(old.chat, preview.request_id)) return old;
  if (old.chat_preview?.request_id === preview.request_id && old.chat_preview.revision >= preview.revision) return old;
  return { ...old, chat_preview: preview };
}
export function loadChat(old: DesktopSnapshot, data: ChatConversation): DesktopSnapshot {
  if (data.meeting_id !== old.meeting?.metadata.id) return old;
  const messages: ChatMessage[] = [...old.chat];
  for (const message of data.messages) {
    const index = messages.findIndex(item => item.id === message.id);
    if (index < 0) messages.push(message);
    else if (!(messages[index].status !== 'pending' && message.status === 'pending')) messages[index] = message;
  }
  const next: DesktopSnapshot = {
    ...old, chat: messages,
    chat_context: data.context && data.context.revision >= old.chat_context.revision ? data.context : old.chat_context,
    chat_preview: old.chat_preview && awaitingAnswer(messages, old.chat_preview.request_id) ? old.chat_preview : null,
    chat_activity: data.activity_request_id && awaitingAnswer(messages, data.activity_request_id) ? data.activity ?? ''
      : messages.some(item => item.status === 'pending') ? old.chat_activity : '',
  };
  return data.preview ? applyChatPreview(next, data.preview) : next;
}
const scoped = new Set(['transcript', 'captions', 'translation.units', 'translation', 'translation.reset', 'translation.status', 'session.source', 'finished', 'progress', 'file.progress']);
export function applyEvent(old: DesktopSnapshot, event: BackendEventEnvelope, now = Date.now()): DesktopSnapshot {
  if (event.seq <= old.sequence) return old;
  const next: DesktopSnapshot = { ...old, sequence: event.seq };
  if (event.type === 'disconnected') return { ...next, connected: false, connectionReady: false, active: false, summary_busy: false, chat_preview: null, preparation: undefined, status: '后端已断开', error: event.message };
  if (event.type === 'connected') return loadHello(next, event.hello);
  const { session_id: session, seq: backendSequence } = event.data;
  if (backendSequence !== undefined && backendSequence <= old.backendSequence) return next;
  if (backendSequence !== undefined) next.backendSequence = backendSequence;
  if (scoped.has(event.name) && session !== undefined && session !== old.session_id) return next;
  // Without session attribution, the controller fetches a meeting-checked snapshot instead.
  if (event.name === 'transcript' && session === undefined) return next;
  switch (event.name) {
    case 'state': {
      const p = event.data.payload;
      const session_id = session === undefined ? old.session_id : session;
      return { ...next, ...p, session_id, status: labels[p.state] ?? p.state,
        preparation: p.state === 'preparing' && session_id === old.session_id ? old.preparation : undefined };
    }
    case 'meeting.loaded': return { ...loadMeeting(next, event.data.payload), session_id: session === undefined ? old.session_id : session };
    case 'meeting.recording': {
      const p = event.data.payload;
      return next.meeting && next.meeting.metadata.id === p.meeting_id
        ? { ...next, meeting: { ...next.meeting, recording_path: p.recording_path } } : next;
    }
    case 'meeting.renamed': {
      const p = event.data.payload;
      return next.meeting && next.meeting.metadata.id === p.id
        ? { ...next, meeting: { ...next.meeting, metadata: p } } : next;
    }
    case 'meeting.deleted': return next.meeting?.metadata.id === event.data.payload.id ? { ...loadMeeting(next, null), error: '' } : next;
    case 'transcript': {
      const p = event.data.payload;
      if (!next.meeting || !next.active || next.mode === 'captions') return next;
      return { ...next, meeting: { ...next.meeting, entries: [...next.meeting.entries.filter(item => item.id !== p.id), p] } };
    }
    case 'captions': {
      const p = event.data.payload;
      return { ...next, captions: p.confirmed.length ? [...next.captions, ...p.confirmed] : next.captions, pending: p.pending };
    }
    case 'captions.reset': return { ...next, session_id: session === undefined ? old.session_id : session, captions: [], pending: null, translation_units: [], translations: [], translation_state: '' };
    case 'translation.units': { const p = event.data.payload; return { ...next, translation_units: [...next.translation_units.filter(item => !p.removed.includes(item.key) && !p.units.some(unit => unit.key === item.key)), ...p.units] }; }
    case 'translation': {
      const p = event.data.payload;
      const previous = next.translations.find(item => item.key === p.key);
      if (previous && previous.generation > p.generation) return next;
      return { ...next, translations: [...next.translations.filter(item => item.key !== p.key), p], translation_state: p.error };
    }
    case 'translation.reset': return { ...next, translations: [], translation_state: '' };
    case 'translation.status': return { ...next, translation_state: event.data.payload };
    case 'configuration': return { ...next, configuration: event.data.payload };
    case 'appearance': return { ...next, configuration: { ...next.configuration, appearance: event.data.payload } };
    case 'session.source': { const p = event.data.payload; return { ...next, audio_source: p, error: p.error || next.error }; }
    // Merge summary entries from a meeting-checked snapshot in the controller.
    case 'summary.summary': return { ...next, summary_state: '总结已保存' };
    case 'summary.busy': return { ...next, summary_busy: event.data.payload, summary_state: event.data.payload ? '正在总结…' : next.summary_state };
    case 'summary.error': return { ...next, summary_state: event.data.payload || '总结失败' };
    case 'summary.export': return next.meeting ? { ...next, meeting: { ...next.meeting, export_error: event.data.payload } } : next;
    case 'chat.updated': return loadChat(next, event.data.payload);
    case 'chat.preview': return applyChatPreview(next, event.data.payload);
    case 'chat.activity': { const p = event.data.payload; return p.meeting_id === next.meeting?.metadata.id && awaitingAnswer(next.chat, p.request_id) ? { ...next, chat_activity: p.activity } : next; }
    case 'finished': return { ...next, finishedSession: session ?? next.session_id, pending: null, preparation: undefined, audio_source: { ...next.audio_source, switching: false, requested_source: null } };
    case 'error': return { ...next, error: event.data.payload || '操作失败' };
    case 'progress': {
      const p = event.data.payload;
      const stage = stageLabels[p.stage] ?? p.stage;
      const status = stage + ' · ' + (p.state === 'reused' ? '已复用' : p.state === 'completed' ? Number(p.seconds).toFixed(1) + 's' : '进行中…');
      return { ...next, status, preparation: old.state === 'preparing' ? { text: status, started: now } : undefined };
    }
    case 'file.progress': return { ...next, status: '已转写 ' + time(event.data.payload.processed_seconds) };
    default: return next;
  }
}
export const stageLabels: Record<string, string> = { startup_total: '准备完成', capture_import: '导入采集依赖', recognizer_import: '导入识别接口', endpoint_import: '导入检测接口', segmentation_prepare: '准备分段模型', vad_prepare: '加载 Silero', endpoint_prepare: '加载 Smart Turn', recognizer_prepare: '准备识别模型', engine_load: '加载识别模型', native_model_validate: '校验 GGUF 格式', native_library: '加载原生运行库', native_weights: '将模型装入设备', native_model: '复用原生模型', warmup: '首次推理预热', stream_setup: '创建识别会话', audio_start: '打开音频设备' };
