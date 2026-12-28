import { recordingBytesPerHour } from './protocol/recording';
import type { BackendEventEnvelope } from './protocol/events';
import type {
  AudioSourceState, ChatContextState, ChatConversation, ChatMessage, ChatPreview, Configuration, DeviceInfo, Hello,
  MeetingData, MeetingItem, Snapshot, TranslationResult, TranslationUnit, VoiceProgress,
} from './protocol/types';

export const labels: Record<string, string> = { idle: '就绪 · 本地识别，自动保存', preparing: '正在准备识别模型…', recording: '正在转写', draining: '正在处理最后几句…', ended: '本次转写已结束', error: '转写已停止，请查看提示' };
export interface DesktopSnapshot extends Omit<Snapshot, 'audio_source' | 'translations' | 'translation_units' | 'translation_state'> {
  speakersAvailable?: boolean;
  playbackAvailable?: boolean;
  voiceProgress?: VoiceProgress;
  backendSequence: number;
  connected: boolean;
  connectionReady: boolean;
  needsRefresh?: boolean;
  status: string;
  preparation?: { text: string; started: number };
  error: string;
  configuration: Configuration;
  meetings: MeetingItem[];
  meetingsReady: boolean;
  meetingsError?: boolean;
  devices: DeviceInfo[];
  selectedDevices: { microphone_id: string | null; system_id: string | null };
  sourceSending: boolean;
  audio_source: AudioSourceState;
  translation_units: TranslationUnit[];
  translations: TranslationResult[];
  retiredTranslationGeneration?: number;
  captureWarnings?: string[];
  translation_state: string;
  chat: ChatMessage[];
  chat_activity: string;
  chat_context: ChatContextState;
  chat_preview: ChatPreview | null;
  finishedSession?: string | null;
}

const summaryHint = '仅总结新增发言，转写自动保存';
const emptyChatContext: ChatContextState = {
  summary: '', through_message: 0, model: '', updated_at: '', status: 'idle', request_id: '', error: '', revision: 0,
};
export const initial: DesktopSnapshot = {
  sequence: 0, backendSequence: 0, session_id: null, state: 'idle', mode: 'idle', active: false,
  connected: false, connectionReady: false, status: '正在连接本地服务…', error: '',
  meeting: null, meetings: [], meetingsReady: false, devices: [],
  selectedDevices: { microphone_id: null, system_id: null }, sourceSending: false,
  captions: [], pending: null, translation_units: [], translations: [], translation_state: '',
  audio_source: { source: 'both' }, summary_busy: false, summary_state: summaryHint,
  configuration: {
    appearance: 'light', captions: { enabled: true, display_mode: 'bilingual', target_language: 'zh' },
    automatic_summary: true, interval_minutes: 5, api_profiles: [], selected_api_profile: 'default',
    prompt_templates: [], selected_prompt_template: 'general', close_to_tray: false, chat_api_profile: null,
    chat_context_tokens: 272000, chat_model: '', chat_reasoning_effort: 'default', recording_retention: 'none',
    recording_retention_count: 10, recording_directory: '', recording_bytes_per_hour: recordingBytesPerHour(0), recording_kbps: 0,
  },
  chat: [], chat_activity: '', chat_context: emptyChatContext, chat_preview: null,
};

export function mergeSnapshot(old: DesktopSnapshot, snapshot: Snapshot): DesktopSnapshot {
  return {
    ...old, ...snapshot,
    sequence: old.sequence, backendSequence: snapshot.sequence,
    voiceProgress: snapshot.meeting && old.voiceProgress?.meeting_id === snapshot.meeting.metadata.id
      ? old.voiceProgress : undefined,
    audio_source: snapshot.audio_source ?? old.audio_source,
    translation_units: snapshot.translation_units ?? [],
    translations: snapshot.translations ?? [],
    retiredTranslationGeneration: snapshot.session_id === old.session_id ? old.retiredTranslationGeneration : undefined,
    captureWarnings: snapshot.session_id === old.session_id && snapshot.meeting?.metadata.id === old.meeting?.metadata.id ? old.captureWarnings : [],
    translation_state: snapshot.translation_state ?? '',
    summary_state: snapshot.summary_state || summaryHint,
    preparation: snapshot.state === 'preparing' && snapshot.session_id === old.session_id ? old.preparation : undefined,
  };
}

export function time(seconds = 0) {
  const total = Math.floor(Math.max(0, seconds));
  return [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60].map(value => String(value).padStart(2, '0')).join(':');
}
export function loadMeeting(old: DesktopSnapshot, meeting: MeetingData | null): DesktopSnapshot {
  return {
    ...old, meeting, voiceProgress: meeting && old.voiceProgress?.meeting_id === meeting.metadata.id
      ? old.voiceProgress : undefined,
    captureWarnings: old.meeting?.metadata.id === meeting?.metadata.id ? old.captureWarnings : [],
    chat: [], chat_activity: '', chat_context: emptyChatContext, chat_preview: null,
    summary_busy: false, summary_state: summaryHint,
  };
}
export function loadHello(old: DesktopSnapshot, hello: Hello): DesktopSnapshot {
  const snapshot = hello.snapshot;
  return {
    ...mergeSnapshot(loadMeeting(old, snapshot.meeting), snapshot), configuration: hello.configuration, speakersAvailable: hello.speakers === true,
    playbackAvailable: hello.playback === true,
    retiredTranslationGeneration: undefined,
    voiceProgress: undefined,
    connected: true, needsRefresh: false, error: '', status: labels[snapshot.state] ?? snapshot.state,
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
  const positions = new Map(messages.map((message, index) => [message.id, index]));
  let reorder = false;
  for (const message of data.messages) {
    const index = positions.get(message.id);
    if (index === undefined) {
      if (messages.length && messages[messages.length - 1].id > message.id) reorder = true;
      positions.set(message.id, messages.length);
      messages.push(message);
    } else {
      const previous = messages[index];
      if (previous.request_id !== message.request_id || previous.role !== message.role) continue;
      if (previous.status === 'pending' || message.status !== 'pending') messages[index] = message;
    }
  }
  if (reorder) messages.sort((a, b) => a.id - b.id);
  const next: DesktopSnapshot = {
    ...old, chat: messages,
    chat_context: data.context && data.context.revision >= old.chat_context.revision ? data.context : old.chat_context,
    chat_preview: old.chat_preview && awaitingAnswer(messages, old.chat_preview.request_id) ? old.chat_preview : null,
    chat_activity: data.activity_request_id && awaitingAnswer(messages, data.activity_request_id) ? data.activity ?? ''
      : messages.some(item => item.status === 'pending') ? old.chat_activity : '',
  };
  return data.preview ? applyChatPreview(next, data.preview) : next;
}
const scoped = new Set(['transcript', 'captions', 'translation.units', 'translation.progress', 'translation.paused', 'translation', 'translation.reset', 'translation.status', 'capture.warning', 'captions.cleared', 'meeting.status', 'session.source', 'finished', 'progress', 'file.progress']);
function resetCaptions(value: DesktopSnapshot, session_id = value.session_id): DesktopSnapshot {
  return { ...value, session_id, voiceProgress: undefined, captureWarnings: [], captions: [], pending: null, translation_units: [], translations: [], translation_state: '', retiredTranslationGeneration: undefined };
}
function resetTranslations(value: DesktopSnapshot, generation?: number | null): DesktopSnapshot {
  const retiredTranslationGeneration = value.translations.reduce((latest, item) =>
    Math.max(latest, item.generation), Math.max(value.retiredTranslationGeneration ?? -1, (generation ?? 0) - 1));
  return { ...value, translations: [], translation_state: '', retiredTranslationGeneration };
}
export function applyEvent(old: DesktopSnapshot, event: BackendEventEnvelope, now = Date.now()): DesktopSnapshot {
  if (event.seq <= old.sequence) return old;
  const next: DesktopSnapshot = { ...old, sequence: event.seq };
  if (event.type === 'timeout') return { ...next, needsRefresh: true, error: event.message };
  if (event.type === 'disconnected') return { ...next, connected: false, connectionReady: false, active: false, summary_busy: false, voiceProgress: undefined,
    translations: next.translations.filter(item => !['running', 'queued'].includes(item.state)), chat_preview: null, preparation: undefined, status: '本地服务已断开', error: event.message };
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
      return { ...(session_id === old.session_id ? next : resetCaptions(next, session_id)), ...p, status: p.mode === 'file' && p.state === 'draining' ? '正在停止文件转写，等待当前片段结束…' : labels[p.state] ?? p.state,
        preparation: p.state === 'preparing' && session_id === old.session_id ? old.preparation : undefined };
    }
    case 'meeting.cleared': return next.meeting?.metadata.id === event.data.payload ? loadMeeting(next, null) : next;
    case 'meeting.loaded': {
      const loaded = loadMeeting(next, event.data.payload);
      return session !== undefined && session !== old.session_id ? resetCaptions(loaded, session) : loaded;
    }
    case 'meeting.resegmented': {
      const meeting = event.data.payload;
      return next.meeting?.metadata.id === meeting.metadata.id ? { ...next, meeting, voiceProgress: undefined } : next;
    }
    case 'meeting.edited': {
      const { meeting_id, edit, caption, translation } = event.data.payload;
      const current = next.meeting;
      if (!current?.edits || current.metadata.id !== meeting_id || (session !== undefined && session !== old.session_id) ||
        (current.edits[edit.entry.id]?.revision ?? 0) >= edit.state.revision) return next;
      const index = current.entries.findIndex(e => e.id === edit.entry.id && e.source_key === edit.entry.source_key);
      if (index < 0) return next;
      const entries = current.entries.slice();
      entries[index] = { ...entries[index], ...edit.entry };
      next.meeting = { ...current, entries, edits: { ...current.edits, [edit.entry.id]: edit.state } };
      if (!caption) return next;
      if (caption.pending) {
        if (next.pending?.key === caption.key) next.pending = caption;
        else if (!translation?.removed.some(key => next.translation_units.some(u => u.key === key))) return next;
      } else {
        next.captions = next.captions.map(item => item.key === caption.key ? caption : item);
      }
      if (translation) {
        const removed = new Set(translation.removed);
        const first = next.translation_units.findIndex(u => removed.has(u.key));
        const units = next.translation_units.filter(u => !removed.has(u.key));
        units.splice(first < 0 ? units.length : first, 0, ...translation.units);
        next.translation_units = units;
        next.translations = next.translations.filter(result => !removed.has(result.key));
        if (old.translations.length !== next.translations.length && !next.translations.some(r => r.error === next.translation_state))
          next.translation_state = '';
      }
      return next;
    }
    case 'meeting.voice.status': {
      const p=event.data.payload;
      return next.connected && p.meeting_id===next.meeting?.metadata.id && (!next.voiceProgress || next.voiceProgress.meeting_id!==p.meeting_id || p.generation>=next.voiceProgress.generation)
        ? {...next,voiceProgress:p} : next;
    }
    case 'meeting.voice': {
      const {meeting_id,entry_id,revision,label}=event.data.payload;
      const m=next.meeting, s=m?.speakers;
      if(!m || m.metadata.id!==meeting_id || !s || s.settings.revision!==revision ||
        s.turns[entry_id]===undefined || s.labels?.[entry_id]?.manual) return next;
      return {...next,meeting:{...m,speakers:{...s,labels:{...s.labels,[entry_id]:label}}}};
    }
    case 'meeting.speakers': {
      const { meeting_id, speakers } = event.data.payload;
      return next.meeting?.metadata.id === meeting_id && (!next.meeting.speakers ||
        speakers.settings.revision > next.meeting.speakers.settings.revision)
        ? { ...next, meeting: { ...next.meeting, speakers } } : next;
    }
    case 'meeting.recording': {
      const p = event.data.payload;
      return next.meeting && next.meeting.metadata.id === p.meeting_id
        ? { ...next, meeting: { ...next.meeting, recording_path: p.recording_path } } : next;
    }
    case 'meeting.status':
    case 'meeting.renamed': {
      const p = event.data.payload;
      return next.meeting && next.meeting.metadata.id === p.id
        ? { ...next, meeting: { ...next.meeting, metadata: p } } : next;
    }
    case 'meeting.deleted': return next.meeting?.metadata.id === event.data.payload.id ? { ...loadMeeting(next, null), error: '' } : next;
    case 'transcript': {
      const p = event.data.payload;
      if (!next.meeting || !next.active || next.mode === 'captions') return next;
      if (next.meeting.edits?.[p.id]?.revision) return next;
      const entries = next.meeting.entries.slice();
      if (!entries.length || entries[entries.length - 1].id < p.id) entries.push(p);
      else {
        const index = entries.findIndex(item => item.id >= p.id);
        if (entries[index].id === p.id) entries[index] = p;
        else entries.splice(index, 0, p);
      }
      const current = next.meeting.speakers;
      const speakers = p.speaker_id !== undefined && current
        ? { ...current, turns: { ...current.turns, [p.id]: p.speaker_id },
            continuations: p.continued_from !== undefined
              ? { ...current.continuations, [p.id]: p.continued_from } : current.continuations,
            sources: p.speaker_source ? { ...current.sources, [p.id]: p.speaker_source } : current.sources } : current;
      return { ...next, meeting: { ...next.meeting, entries, speakers } };
    }
    case 'captions': {
      const p = event.data.payload;
      return { ...next, captions: p.confirmed.length ? [...next.captions, ...p.confirmed] : next.captions, pending: p.pending };
    }
    case 'captions.cleared':
    case 'captions.reset': return resetCaptions(next, session);
    case 'translation.units': {
      const { units, removed } = event.data.payload;
      const changed = new Map(units.map(unit => [unit.key, unit]));
      const retired = new Set(removed);
      const retained = next.translation_units.filter(item => {
        if (changed.has(item.key)) retired.add(item.key);
        return !retired.has(item.key);
      });
      // A pending key can be reused. Once its text changes or disappears,
      // never revive an earlier translation when the same text recurs.
      const translations = retired.size ? next.translations.filter(item => {
        const unit = changed.get(item.key);
        return !retired.has(item.key) || (unit?.text === item.source_text && unit.pending === item.pending);
      }) : next.translations;
      const cleared = next.translations.length !== translations.length && !translations.some(r => r.error === next.translation_state);
      return { ...next, translation_units: [...retained, ...units], translations, translation_state: cleared ? '' : next.translation_state };
    }
    case 'translation.progress':
    case 'translation': {
      const p = event.data.payload;
      if (p.target_language !== next.configuration.captions.target_language ||
        p.generation <= (next.retiredTranslationGeneration ?? -1)) return next;
      if (!next.translation_units.some(unit => unit.key === p.key && unit.text === p.source_text && unit.pending === p.pending)) return next;
      const index = next.translations.findIndex(item => item.key === p.key);
      if (index >= 0 && next.translations[index].generation > p.generation) return next;
      const translations = next.translations.slice();
      translations[index < 0 ? translations.length : index] = p;
      const retry = p.state === 'queued' && next.translations[index]?.error === next.translation_state;
      return { ...next, translations, translation_state: event.name === 'translation.progress' && !retry ? next.translation_state : p.error };
    }
    case 'translation.reset': return resetTranslations(next, event.data.payload);
    case 'translation.paused': return {
      ...resetTranslations(next, event.data.payload),
      translations: next.translations.filter(item => item.state === 'ready'),
      translation_state: next.translations.length ? '' : next.translation_state,
    };
    case 'translation.status': return { ...next, translation_state: event.data.payload };
    case 'configuration': {
      const configuration = event.data.payload;
      const before = old.configuration.captions, after = configuration.captions;
      // Profile edits can publish configuration before translation.reset.
      const changed = before.target_language !== after.target_language ||
        (before.api_profile_id || old.configuration.selected_api_profile) !== (after.api_profile_id || configuration.selected_api_profile);
      return { ...(changed && next.translations.length ? resetTranslations(next) : next), configuration };
    }
    case 'appearance': return { ...next, configuration: { ...next.configuration, appearance: event.data.payload } };
    case 'session.source': { const p = event.data.payload; return { ...next, audio_source: p, error: p.error || next.error }; }
    // Apply contiguous updates here. The controller repairs gaps using a checked snapshot.
    case 'summary.summary': {
      const p = event.data.payload;
      const meeting = next.meeting;
      if (!meeting || p.meeting_id !== meeting.metadata.id) return next;
      const last = meeting.summaries[meeting.summaries.length - 1];
      if (p.id !== (last?.id ?? 0) + 1 || p.first_entry !== (last?.last_entry ?? 0) + 1 ||
          p.last_entry < p.first_entry || p.last_entry < meeting.metadata.summary_cursor) return next;
      return { ...next, summary_state: '总结已保存', meeting: { ...meeting,
        metadata: { ...meeting.metadata, summary_cursor: p.last_entry }, summaries: [...meeting.summaries, p] } };
    }
    case 'summary.busy': return { ...next, summary_busy: event.data.payload, summary_state: event.data.payload ? '正在总结…' : next.summary_state };
    case 'summary.error': return { ...next, summary_state: event.data.payload || '总结失败' };
    case 'summary.export': return next.meeting ? { ...next, meeting: { ...next.meeting, export_error: event.data.payload } } : next;
    case 'chat.updated': return loadChat(next, event.data.payload);
    case 'chat.preview': return applyChatPreview(next, event.data.payload);
    case 'chat.activity': { const p = event.data.payload; return p.meeting_id === next.meeting?.metadata.id && awaitingAnswer(next.chat, p.request_id) ? { ...next, chat_activity: p.activity } : next; }
    case 'finished': return { ...next, finishedSession: session ?? next.session_id, pending: null, preparation: undefined, audio_source: { ...next.audio_source, switching: false, requested_source: null } };
    case 'capture.warning': {
      const message = event.data.payload;
      const prefix = message.match(/^(麦克风|系统声音)音频不连续或时间戳异常共 /)?.[0];
      const previous = (next.captureWarnings ?? []).filter(line => prefix ? !line.startsWith(prefix) : line !== message);
      return { ...next, captureWarnings: [...previous, message].slice(-5) };
    }
    case 'error': return { ...next, error: event.data.payload || '操作失败' };
    case 'progress': {
      const p = event.data.payload;
      const stage = stageLabels[p.stage] ?? p.stage;
      const status = stage + ' · ' + (p.state === 'reused' ? '已复用' : p.state === 'completed' ? Number(p.seconds).toFixed(1) + 's' : '进行中…');
      return { ...next, status, preparation: old.state === 'preparing' ? { text: status, started: now } : undefined };
    }
    case 'file.progress': {
      const seconds = event.data.payload.processed_seconds;
      const meeting = next.meeting, progress = meeting?.metadata.file_progress;
      return { ...next, status: next.state === 'draining' ? next.status : '已转写 ' + time(seconds),
        meeting: meeting && progress ? { ...meeting, metadata: { ...meeting.metadata,
          file_progress: { ...progress, processed_ms: Math.round(seconds * 1000) } } } : meeting };
    }
    default: return next;
  }
}
export const stageLabels: Record<string, string> = { file_decode: '解码录音', startup_total: '准备完成', capture_import: '准备录音设备', recognizer_import: '准备语音识别', endpoint_import: '准备语音检测', segmentation_prepare: '准备分段模型', vad_prepare: '加载语音检测模型', endpoint_prepare: '加载断句模型', recognizer_prepare: '准备识别模型', engine_load: '加载识别模型', native_model_validate: '检查模型格式', native_library: '加载识别引擎', native_weights: '将模型装入设备', native_model: '复用原生模型', warmup: '模型预热', stream_setup: '创建识别会话', audio_start: '打开音频设备' };
