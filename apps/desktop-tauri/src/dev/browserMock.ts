// Synthetic presentation fixtures. This module is dynamically imported only in browser development.
import { initial } from '../model';
import type { BackendMethod } from '../protocol/client';
import { createMockRegistry, type EmitMockEvent } from './mock';

type Fixture = Record<string, any>;
const query = new URLSearchParams(location.search);
const listeners = new Map<string, Set<(value: any) => void>>();
const channel = new BroadcastChannel('yanchuan-tauri-ui-preview');
const clone = <T,>(value: T): T => structuredClone(value);
let seq = 0, backendSeq = 0, watching = query.has('watch');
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
const meeting = { directory: 'TAURI_UI_PREVIEW_FIXTURE/meeting-1', metadata: { id: 'preview-1', title: 'Tauri 会议界面无声预览', started_at: started, ended_at: ended, status: 'ended' }, entries: [{ id: 1, source_key: 'sentence-1', start_seconds: 0, end_seconds: 4, text: '甚至出现交易几乎停滞的情况。' }], summaries: [{ id: 1, first_entry: 1, last_entry: 1, start_seconds: 0, end_seconds: 4, text: query.has('markdown') ? markdown : summary }], export_error: '' };
const earlier = { ...clone(meeting), directory: 'TAURI_UI_PREVIEW_FIXTURE/meeting-2', metadata: { ...meeting.metadata, id: 'preview-2', title: '更早的会议记录', started_at: new Date(today.getTime() - 86400000).toISOString(), ended_at: new Date(today.getTime() - 86400000 + 900000).toISOString() }, entries: [{ id: 1, source_key: 'other', start_seconds: 0, end_seconds: 5, text: '这是另一场会议的独立记录。' }], summaries: [] };
let meetings = query.has('empty') ? [] : [meeting, earlier];
const configuration: Fixture = { ...clone(initial.configuration), appearance: query.get('theme') === 'dark' ? 'dark' : 'light', automatic_summary: false, interval_minutes: 5, close_to_tray: false, captions: { enabled: true, display_mode: ['original', 'translated'].includes(query.get('display') ?? '') ? query.get('display') : 'bilingual', target_language: 'en' } };
const snapshot: Fixture = { sequence: 0, session_id: 'preview-session', state: 'ended', mode: 'meeting', active: false, meeting: meetings[0] ?? null, captions: [{ key: 'sentence-1', text: '甚至出现交易几乎停滞的情况。', start_seconds: 0 }], pending: null, translation_units: [{ key: 'sentence-1', text: '甚至出现交易几乎停滞的情况。', start_seconds: 0, source_language: 'zh', pending: false }], translations: [{ key: 'sentence-1', source_text: '甚至出现交易几乎停滞的情况。', text: 'This is a silent verification of the public audio sample.', target_language: 'en', state: 'ready', error: '', generation: 1 }], audio_source: { source: 'both', switching: false }, summary_state: '总结已保存', summary_busy: false };
const hello = () => clone({ protocol: 1, configuration, snapshot });
let caption: Fixture = { ...clone(snapshot), connected: true, status: '就绪', error: '', configuration, watching };
function emit(name: string, value: unknown) { listeners.get(name)?.forEach(handler => handler(clone(value))); }
channel.onmessage = event => { if (event.data.name === 'caption-state') { caption = event.data.value; emit('caption-state', caption); } };
export async function listen<T>(name: string, handler: (value: T) => void) {
  let set = listeners.get(name); if (!set) listeners.set(name, set = new Set());
  set.add(handler); return () => { set.delete(handler); };
}
const event: EmitMockEvent = (name, payload) => {
  backendSeq++; snapshot.sequence = backendSeq;
  emit('backend-event', { seq: ++seq, type: 'event', name, data: { type: 'event', seq: backendSeq, session_id: snapshot.session_id, name, payload } });
};
const mocks = createMockRegistry(event);
async function backend(method: BackendMethod, params: Fixture) {
  if (mocks.has(method)) return mocks.call(method, params);
  switch (method) {
    case 'configuration.get': return clone(configuration);
    case 'snapshot': return clone(snapshot);
    case 'devices.list': return [{ id: 'preview-system', name: '扬声器（开发预览）', kind: 'system' }, { id: 'preview-microphone', name: '麦克风（开发预览）', kind: 'microphone' }];
    case 'meetings.list': return clone(meetings.map(item => ({ directory: item.directory, title: item.metadata.title, started_at: item.metadata.started_at, ended_at: item.metadata.ended_at, status: item.metadata.status })));
    case 'meetings.open': {
      const item = meetings.find(item => item.directory === params.directory); if (!item) throw '会议记录不存在';
      snapshot.meeting = clone(item); event('meeting.loaded', snapshot.meeting); return clone(snapshot.meeting);
    }
    case 'meetings.rename': {
      if (!params.title.trim()) throw '会议名称不能为空';
      snapshot.meeting.metadata.title = params.title.trim();
      meetings = meetings.map(item => item.metadata.id === snapshot.meeting.metadata.id ? clone(snapshot.meeting) : item);
      event('meeting.renamed', snapshot.meeting.metadata); return clone(snapshot.meeting.metadata);
    }
    case 'meetings.delete': {
      const item = meetings.find(item => item.directory === params.directory); if (!item) throw '会议记录不存在';
      meetings = meetings.filter(value => value !== item);
      const deleted = { id: item.metadata.id, directory: item.directory, title: item.metadata.title, current: snapshot.meeting?.metadata.id === item.metadata.id };
      if (deleted.current) snapshot.meeting = null;
      event('meeting.deleted', deleted); return deleted;
    }
    case 'chat.list': return { meeting_id: snapshot.meeting?.metadata.id ?? null, messages: snapshot.meeting?.metadata.id === 'preview-1' ? [{ id: 1, request_id: 'preview-q', role: 'user', text: '原文主要说了什么？请简短回答，并引用时间戳。', status: 'completed' }, { id: 2, request_id: 'preview-q', role: 'assistant', text: query.has('markdown') ? markdown : '原文提到交易几乎停滞的情况（00:00:00 — 00:00:04）。\n\n' + summary, status: 'completed', model: '本地测试响应' }] : [] };
    case 'appearance.set': configuration.appearance = params.mode; event('appearance', params.mode); return params.mode;
    case 'session.start':
      snapshot.active = true; snapshot.mode = params.mode; snapshot.state = 'recording'; snapshot.session_id = 'preview-session-' + (seq + 1);
      if (params.mode !== 'captions') {
        snapshot.meeting = { ...clone(meeting), directory: 'TAURI_UI_PREVIEW_FIXTURE/new-' + seq, metadata: { ...meeting.metadata, id: 'preview-new-' + seq, title: params.title || '新会议', started_at: new Date().toISOString(), ended_at: null }, entries: [], summaries: [] };
        meetings.unshift(snapshot.meeting); event('meeting.loaded', snapshot.meeting);
      }
      snapshot.audio_source = { source: params.selection.source, switching: false };
      event('state', { state: 'recording', mode: params.mode, active: true }); event('captions.reset', null);
      snapshot.captions = []; snapshot.pending = { key: 'pending-preview', text: '这是开发预览字幕，不会打开音频设备。', start_seconds: 0, pending: true };
      snapshot.translation_units = []; snapshot.translations = [];
      event('captions', { confirmed: [], pending: snapshot.pending }); return { session_id: snapshot.session_id };
    case 'session.stop': snapshot.active = false; snapshot.state = 'ended'; snapshot.pending = null; event('state', { state: 'ended', mode: snapshot.mode, active: false }); event('finished', null); return true;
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
export async function invoke<T>(command: string, args: Fixture): Promise<T> {
  let result: unknown = null;
  switch (command) {
    case 'startup_info': result = { theme: configuration.appearance, verify_startup: query.has('verify-startup'), verify_exit: query.has('verify-exit'), verify_pcm: null, version: '0.1.0' }; break;
    case 'backend_subscribe': result = { hello: hello(), connected: true, events: [] }; break;
    case 'backend_connect': result = hello(); emit('backend-event', { seq: ++seq, type: 'connected', hello: result }); break;
    case 'backend_call': result = await backend(args.method, args.params); break;
    case 'set_theme': configuration.appearance = args.mode; break;
    case 'startup_stage': document.documentElement.dataset[args.name] = 'ready'; break;
    case 'captions_state':
      if (args.value) { caption = { ...clone(args.value), watching }; channel.postMessage({ name: 'caption-state', value: caption }); }
      result = clone(caption); break;
    case 'captions_set_watch': watching = args.enabled; caption.watching = watching; emit('caption-state', caption); break;
    case 'captions_open': window.open('/?captions&theme=' + configuration.appearance, 'captions-preview', 'width=780,height=290'); break;
    case 'captions_close': break;
    case 'clipboard_write': await navigator.clipboard.writeText(args.text); break;
    case 'open_directory':
    case 'reveal_file':
    case 'open_backend_log': break;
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
