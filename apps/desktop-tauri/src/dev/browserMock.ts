// Synthetic presentation fixtures. This module is dynamically imported only in browser development.
import { version } from '../../package.json';
import { initial } from '../model';
import type { BackendMethod, BackendResult } from '../protocol/client';
import type { BackendEventEnvelope, BackendEventName, BackendPayloads } from '../protocol/events';
import type { CaptionSettings, CaptionState, Configuration, MeetingData, Snapshot } from '../protocol/types';
import { createMockRegistry, type EmitMockEvent } from './mock';

type Fixture = Record<string, any>;
type CaptionMessage = { name: 'caption-state'; value: CaptionState }
  | { name: 'caption-state.request' | 'caption-state.closed' }
  | { name: 'captions.configure'; id: string; value: CaptionSettings }
  | { name: 'captions.configured'; id: string; success: boolean };
type MockEvent = { [K in BackendEventName]: { name: K; payload: BackendPayloads[K] } }[BackendEventName];

export function createBrowserMock(query: URLSearchParams, channel: Pick<BroadcastChannel, 'onmessage' | 'postMessage'>) {
  const listeners = new Map<string, Set<(value: any) => void>>();
  const isCaption = query.has('captions');
  const profiling = query.has('profile') && !isCaption;
  const requests = new Map<string, number>();
  const commands = new Map<string, number>();
  const clone = <T,>(value: T): T => structuredClone(value);
  let seq = 0, backendSeq = 0, deviceReads = 0, watching = query.has('watch');
  let captionVisibility = { visible: false, epoch: 0, revision: 0 };
  const today = new Date(); today.setHours(10, 30, 0, 0);
  const started = today.toISOString(), ended = new Date(today.getTime() + 4 * 1000).toISOString();
  const markdown = [
    '## 会议结论', '', '**准确率**与 *时延*，行内公式 $x_i^2$，另一种 \\(a+b\\)。', '',
    '\\[', '\\frac{1}{n}\\sum_{i=1}^{n}x_i', '\\]', '',
    '- 第一项', '  - 嵌套项', '- [x] 已确认', '',
    '| 指标 | 数值 |', '| --- | --- |', '| 时延 | 1 秒 |', '',
    String.fromCharCode(96) + '\\(code\\)' + String.fromCharCode(96) + ' 和 ' + String.fromCharCode(96) + '$raw$' + String.fromCharCode(96) + ' 保留为代码。', '',
    String.fromCharCode(96).repeat(3) + 'text', '\\[not math\\]', String.fromCharCode(96).repeat(3), '',
    '[参考资料](https://example.com) · 00:00:00', '',
    ...['E=mc^2', '\\frac{a+b}{c_d}', '\\sum_{i=1}^{n} x_i', '\\int_0^\\infty e^{-x}\\,dx=1', '\\begin{pmatrix}a&b\\\\c&d\\end{pmatrix}', '\\begin{aligned}a&=b+c\\\\d&=e-f\\end{aligned}'].flatMap(formula => ['$$', formula, '$$', '']),
  ].join('\n');
  const summary = '# 无声验证回答\n\n公开音频用于验证真实识别，以下是固定的本地测试响应。\n\n- **转写**、总结、问答和笔记分别保存。\n- 内联公式 $x_i^2+y_i^2=r^2$，以及显示公式：\n\n$$\nE=mc^2\n$$\n\n| 项目 | 状态 |\n| --- | --- |\n| Markdown | 完成 |\n| 公式 | 完成 |\n\n' + String.fromCharCode(96).repeat(3) + 'python\nprint("silent verification")\n' + String.fromCharCode(96).repeat(3) + '\n\n> 所有内容均为生成的测试数据。';
  const meeting: MeetingData = { directory: 'TAURI_UI_PREVIEW_FIXTURE/meeting-1', metadata: { id: 'preview-1', title: 'Tauri 会议界面无声预览', started_at: started, ended_at: ended, status: 'ended', summary_cursor: 1 }, entries: [{ id: 1, source_key: 'sentence-1', start_seconds: 0, end_seconds: 4, text: '甚至出现交易几乎停滞的情况。' }], summaries: [{ id: 1, first_entry: 1, last_entry: 1, start_seconds: 0, end_seconds: 4, text: query.has('markdown') ? markdown : summary, model: '', created_at: ended }], export_error: '' };
  const earlier: MeetingData = { ...clone(meeting), directory: 'TAURI_UI_PREVIEW_FIXTURE/meeting-2', metadata: { ...meeting.metadata, id: 'preview-2', title: '更早的会议记录', started_at: new Date(today.getTime() - 86400000).toISOString(), ended_at: new Date(today.getTime() - 86400000 + 900000).toISOString(), summary_cursor: 0 }, entries: [{ id: 1, source_key: 'other', start_seconds: 0, end_seconds: 5, text: '这是另一场会议的独立记录。' }], summaries: [] };
  let meetings = query.has('empty') ? [] : [meeting, earlier];
  const display = query.get('display');
  const configuration: Configuration = { ...clone(initial.configuration), appearance: query.get('theme') === 'dark' ? 'dark' : 'light', automatic_summary: false, interval_minutes: 5, close_to_tray: false, captions: { enabled: true, display_mode: display === 'original' || display === 'translated' ? display : 'bilingual', target_language: 'en' } };
  const snapshot: Snapshot = { sequence: 0, session_id: 'preview-session', state: 'ended', mode: 'meeting', active: false, meeting: meetings[0] ?? null, captions: [{ key: 'sentence-1', text: '甚至出现交易几乎停滞的情况。', start_seconds: 0 }], pending: null, translation_units: [{ key: 'sentence-1', text: '甚至出现交易几乎停滞的情况。', start_seconds: 0, source_language: 'zh', pending: false }], translations: [{ key: 'sentence-1', source_text: '甚至出现交易几乎停滞的情况。', text: 'This is a silent verification of the public audio sample.', target_language: 'en', state: 'ready', error: '', generation: 1, start_seconds: 0, pending: false }], audio_source: { source: 'both', switching: false }, summary_state: meetings.length ? '总结已保存' : initial.summary_state, summary_busy: false };
  const hello = () => clone({ protocol: 1, configuration, snapshot });
  let caption: CaptionState = { state: snapshot.state, active: snapshot.active, mode: snapshot.mode, session_id: snapshot.session_id,
    captions: snapshot.captions, pending: snapshot.pending, connected: true, status: '就绪', error: '', audio_source: { source: 'both' },
    translation_units: snapshot.translation_units ?? [], translations: snapshot.translations ?? [], translation_state: '',
    configuration: { appearance: configuration.appearance, captions: { ...configuration.captions } }, watching };
  const summaries = new Map<string, Pick<Snapshot, 'summary_busy' | 'summary_state'>>();
  const captionRequests = new Map<string, (success: boolean) => void>();
  const post = (message: CaptionMessage) => channel.postMessage(message);
  function emit(name: string, value: unknown) { listeners.get(name)?.forEach(handler => handler(clone(value))); }
  channel.onmessage = ({ data }: MessageEvent<CaptionMessage>) => {
    if (isCaption) {
      if (data.name === 'caption-state') { caption = { ...data.value, watching }; emit('caption-state', caption); }
      if (data.name === 'captions.configured') captionRequests.get(data.id)?.(data.success);
    } else if (data.name === 'caption-state.request' || data.name === 'caption-state.closed') {
      captionVisibility = { visible: data.name === 'caption-state.request', epoch: captionVisibility.epoch + 1, revision: 0 };
      emit('caption-visibility', captionVisibility);
    } else if (data.name === 'captions.configure') {
      void backend('captions.configure', captionSettings(data.value)).then(
        () => post({ name: 'captions.configured', id: data.id, success: true }),
        () => post({ name: 'captions.configured', id: data.id, success: false }));
    }
  };
  function captionSettings(value: CaptionSettings): CaptionSettings {
    const { enabled, display_mode, target_language, api_profile_id } = value;
    return { enabled, display_mode, target_language, api_profile_id };
  }
  async function listen<T>(name: string, handler: (value: T) => void) {
    let set = listeners.get(name); if (!set) listeners.set(name, set = new Set());
    set.add(handler); return () => { set.delete(handler); };
  }
  const event: EmitMockEvent = (name, payload, meetingId) => {
    const update = { name, payload } as MockEvent;
    if (update.name === 'configuration') Object.assign(configuration, clone(update.payload));
    if (update.name === 'summary.busy' || update.name === 'summary.summary' || update.name === 'summary.error' || update.name === 'summary.export') {
      const item = meetings.find(item => item.metadata.id === (meetingId ?? snapshot.meeting?.metadata.id));
      if (!item) return;
      const status = summaries.get(item.metadata.id) ?? { summary_busy: false, summary_state: initial.summary_state };
      switch (update.name) {
        case 'summary.busy':
          status.summary_busy = update.payload;
          if (update.payload) status.summary_state = '正在总结…';
          break;
        case 'summary.error': status.summary_state = update.payload || '总结失败'; break;
        case 'summary.summary':
          item.summaries = [...item.summaries.filter(entry => entry.id !== update.payload.id), clone(update.payload)];
          item.metadata.summary_cursor = update.payload.last_entry;
          status.summary_state = '总结已保存';
          break;
        case 'summary.export': item.export_error = update.payload; break;
      }
      summaries.set(item.metadata.id, status);
      if (item.metadata.id !== snapshot.meeting?.metadata.id) return;
      snapshot.meeting = item;
      Object.assign(snapshot, status);
    }
    backendSeq++; snapshot.sequence = backendSeq;
    const value = { seq: ++seq, type: 'event', name, data: { type: 'event', seq: backendSeq, session_id: snapshot.session_id, name, payload } } as BackendEventEnvelope;
    emit('backend-event', value);
  };
  const readChat = (id: string): Promise<BackendResult<'chat.list'>> => mocks.call('chat.list', {}, id);
  const mocks = createMockRegistry(event, {
    meeting: id => clone(id === undefined ? snapshot.meeting : meetings.find(item => item.metadata.id === id) ?? null),
    configuration: () => configuration, chat: readChat,
    summaryError: query.has('summary-error') ? '总结失败' : '',
    exportError: query.has('export-error') ? '会议内容已保存，导出文件写入失败；请检查目录权限或磁盘空间后重试导出。' : '',
  });
  async function backend(method: BackendMethod, params: Fixture) {
    if (profiling) requests.set(method, (requests.get(method) ?? 0) + 1);
    if (method === 'devices.list' && query.has('devices-drop') && deviceReads++ > 0) return [];
    if (method === 'chat.send' && query.has('chat-send-error')) {
      await new Promise(resolve => setTimeout(resolve, 700));
      throw new Error('模拟发送失败');
    }
    if (mocks.has(method)) return mocks.call(method, params);
    switch (method) {
      case 'configuration.get': return clone(configuration);
      case 'snapshot': return clone(snapshot);
      case 'meetings.list': return clone(meetings.map(item => ({ directory: item.directory, title: item.metadata.title, started_at: item.metadata.started_at, ended_at: item.metadata.ended_at, status: item.metadata.status })));
      case 'meetings.open': {
        const item = meetings.find(item => item.directory === params.directory); if (!item) throw '会议记录不存在';
        snapshot.meeting = item;
        const status = summaries.get(item.metadata.id);
        snapshot.summary_busy = status?.summary_busy ?? false;
        snapshot.summary_state = status?.summary_state ?? (item.summaries.length ? '总结已保存' : initial.summary_state);
        event('meeting.loaded', item);
        if (snapshot.summary_busy) event('summary.busy', true);
        else if (status?.summary_state === '总结已保存' && item.summaries.length) event('summary.summary', item.summaries[item.summaries.length - 1]);
        else if (status?.summary_state) event('summary.error', status.summary_state);
        return clone(item);
      }
      case 'meetings.rename': {
        if (!params.title.trim()) throw '会议名称不能为空';
        if (!snapshot.meeting) throw '请先打开会议';
        snapshot.meeting.metadata.title = params.title.trim();
        event('meeting.renamed', snapshot.meeting.metadata); return clone(snapshot.meeting.metadata);
      }
      case 'meetings.delete': {
        const item = meetings.find(item => item.directory === params.directory); if (!item) throw '会议记录不存在';
        meetings = meetings.filter(value => value !== item);
        summaries.delete(item.metadata.id);
        const deleted = { id: item.metadata.id, directory: item.directory, title: item.metadata.title, current: snapshot.meeting?.metadata.id === item.metadata.id };
        if (deleted.current) { snapshot.meeting = null; snapshot.summary_busy = false; snapshot.summary_state = initial.summary_state; }
        event('meeting.deleted', deleted); return deleted;
      }
      case 'appearance.set': configuration.appearance = params.mode; event('appearance', params.mode); return params.mode;
      case 'session.start':
        snapshot.active = true; snapshot.mode = params.mode; snapshot.state = profiling ? 'preparing' : 'recording'; snapshot.session_id = 'preview-session-' + (seq + 1);
        if (params.mode !== 'captions') {
          snapshot.meeting = { ...clone(meeting), directory: 'TAURI_UI_PREVIEW_FIXTURE/new-' + seq, metadata: { ...meeting.metadata, id: 'preview-new-' + seq, title: params.title || '新会议', started_at: new Date().toISOString(), ended_at: null, summary_cursor: 0 }, entries: [], summaries: [] };
          snapshot.summary_busy = false; snapshot.summary_state = initial.summary_state;
          meetings.unshift(snapshot.meeting); event('meeting.loaded', snapshot.meeting);
        }
        snapshot.audio_source = { source: params.selection.source, switching: false };
        event('state', { state: snapshot.state, mode: params.mode, active: true }); event('captions.reset', null);
        snapshot.captions = []; snapshot.pending = profiling ? null : { key: 'pending-preview', text: '这是开发预览字幕，不会打开音频设备。', start_seconds: 0, pending: true };
        snapshot.translation_units = []; snapshot.translations = [];
        if (profiling) event('progress', { stage: 'engine_load', state: 'started', seconds: 0 });
        event('captions', { confirmed: [], pending: snapshot.pending }); return { session_id: snapshot.session_id };
      case 'session.stop':
        if (profiling && snapshot.meeting) {
          snapshot.meeting.metadata.ended_at = new Date().toISOString();
          snapshot.meeting.metadata.status = 'ended';
        }
        snapshot.active = false; snapshot.state = 'ended'; snapshot.pending = null;
        event('state', { state: 'ended', mode: snapshot.mode, active: false }); event('finished', null); return true;
      case 'session.source': snapshot.audio_source = { source: params.source, switching: false }; event('session.source', snapshot.audio_source); return clone(snapshot.audio_source);
      case 'subtitle.split': {
        // Approximate fixture wrapping only; production delegates all splitting to the backend.
        const lines: string[] = []; let line = '', width = 0;
        for (const glyph of Array.from(params.text as string)) { const size = params.glyph_widths[glyph] ?? 26; if (line && width + size > params.width) { lines.push(line); line = ''; width = 0; } line += glyph; width += size; }
        if (line) lines.push(line); return lines;
      }
      case 'captions.watch': return params.enabled;
      case 'window.configure': configuration.close_to_tray = params.close_to_tray; return configuration.close_to_tray;
      default: throw '开发预览未实现方法：' + method;
    }
  }
  async function invoke<T>(command: string, args: Fixture): Promise<T> {
    if (profiling && command !== 'backend_call') commands.set(command, (commands.get(command) ?? 0) + 1);
    let result: unknown = null;
    switch (command) {
      case 'startup_info': result = { theme: configuration.appearance, verify_startup: query.has('verify-startup'), verify_exit: query.has('verify-exit'), verify_pcm: null, version }; break;
      case 'backend_subscribe': result = { hello: hello(), connected: true, events: [] }; break;
      case 'backend_connect': result = hello(); emit('backend-event', { seq: ++seq, type: 'connected', hello: result }); break;
      case 'backend_call':
        if (isCaption && args.method === 'captions.configure') {
          const id = crypto.randomUUID();
          result = await new Promise<boolean>((resolve, reject) => {
            const done = (success: boolean) => {
              clearTimeout(timeout); captionRequests.delete(id);
              if (success) resolve(true); else reject(new Error('无法保存字幕翻译设置。'));
            };
            const timeout = setTimeout(() => done(false), 5000);
            captionRequests.set(id, done);
            post({ name: 'captions.configure', id, value: captionSettings(args.params) });
          });
        } else result = await backend(args.method, args.params);
        break;
      case 'set_theme': configuration.appearance = args.mode; break;
      case 'startup_stage': document.documentElement.dataset[args.name] = 'ready'; break;
      case 'captions_visibility': result = clone(captionVisibility); break;
      case 'captions_ready':
      case 'captions_status': break;
      case 'captions_state':
        if (!isCaption && args.value) {
          caption = { ...clone(args.value), watching };
          post({ name: 'caption-state', value: caption });
          result = null; break;
        } else if (isCaption) post({ name: 'caption-state.request' });
        result = clone(caption); break;
      case 'captions_set_watch': watching = args.enabled; caption.watching = watching; emit('caption-state', caption); break;
      case 'captions_open': window.open('/?captions&theme=' + configuration.appearance, 'captions-preview', 'width=780,height=290'); break;
      case 'captions_close': break;
      case 'clipboard_write': await navigator.clipboard.writeText(args.text); break;
      case 'open_directory':
      case 'reveal_file':
      case 'open_backend_log': break;
      case 'lexicon_export': result = false; break;
      case 'pick_folder': result = 'TAURI_UI_PREVIEW_FIXTURE/models'; break;
      case 'pick_model_file': result = 'TAURI_UI_PREVIEW_FIXTURE/models/preview.gguf'; break;
      case 'captions_resize': window.resizeTo(780, args.expanded ? 600 : 290); break;
      case 'captions_presentation': result = args.value ?? {}; break;
      case 'verification_report': document.documentElement.dataset.verification = JSON.stringify(args.value); break;
      case 'app_exit': document.documentElement.dataset.exited = 'true'; break;
      default: throw '开发预览未实现命令：' + command;
    }
    return result as T;
  }
  const profile = profiling ? {
    counts: () => ({ backend: Object.fromEntries(requests), commands: Object.fromEntries(commands) }),
    beginRecording() {
      if (snapshot.state !== 'preparing') throw new Error('Expected preparing mock meeting');
      event('progress', { stage: 'engine_load', state: 'completed', seconds: 2 });
      snapshot.state = 'recording';
      event('state', { state: 'recording', mode: 'meeting', active: true });
    },
    pushCaption(index: number) {
      if (snapshot.state !== 'recording' || !snapshot.meeting) throw new Error('Expected recording mock meeting');
      const seconds = index / 2;
      const id = snapshot.meeting.entries.length + 1;
      const key = 'profile-' + id;
      const text = '这是无声性能测量用的合成会议字幕，第 ' + id + ' 段。';
      const confirmed = index % 4 === 0 ? [{ key, text, start_seconds: seconds - 1.5 }] : [];
      if (confirmed.length) {
        const entry = { id, source_key: key, text, start_seconds: seconds - 1.5, end_seconds: seconds };
        snapshot.meeting.entries.push(entry);
        snapshot.captions.push(...confirmed);
        event('transcript', entry);
      }
      snapshot.pending = { key: 'profile-pending', text: '模拟待定字幕 ' + index, start_seconds: seconds, pending: true };
      event('captions', { confirmed, pending: snapshot.pending });
    },
  } : undefined;
  return { invoke, listen, profile };
}

let browserMock: ReturnType<typeof createBrowserMock> | undefined;
function currentMock() {
  if (browserMock) return browserMock;
  const query = new URLSearchParams(location.search), channel = new BroadcastChannel('yanchuan-tauri-ui-preview');
  if (query.has('captions')) addEventListener('pagehide', () => channel.postMessage({ name: 'caption-state.closed' }));
  return browserMock = createBrowserMock(query, channel);
}
export const invoke: ReturnType<typeof createBrowserMock>['invoke'] = (command, args) => currentMock().invoke(command, args);
export const listen: ReturnType<typeof createBrowserMock>['listen'] = (name, handler) => currentMock().listen(name, handler);
export const profilePreview = () => currentMock().profile;
