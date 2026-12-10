import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { Main } from '../App';
import Caption from '../Caption';
import { HistoryMeetingActions } from '../features/notes-export';
import { applyEvent, initial, loadChat, loadHello, loadMeeting } from '../model';
import type { BackendMethod, BackendParams, BackendResult } from '../protocol/client';
import type { BackendEventEnvelope, BackendEventName, BackendPayloads } from '../protocol/events';
import type { AudioSourceState, ChatConversation, ChatMessage, Hello, MeetingData, Snapshot, StartupInfo, SummaryEntry } from '../protocol/types';
import { subscribeEvent } from '../state/events';
import { createViewState, describeView, type MainView } from '../state/view';
import { IconButton } from '../ui/IconButton';
import { Flyout } from '../ui/Flyout';
import { captionWindowExpanded, compact, meetingGroups } from '../state/projections';
import styles from '../App.css?raw';
import { DesktopState, type DesktopClient } from '../state/desktop';
import { formatClipboard, normalizeMath, renderMarkdown } from '../Markdown';
const check = (condition: unknown, message: string) => { if (!condition) throw new Error(message); };
const clone = <T,>(value: T): T => structuredClone(value);
function deferred<T>() { let resolve!: (value: T) => void; const promise = new Promise<T>(value => { resolve = value; }); return { promise, resolve }; }
const meeting = (id: string): MeetingData => ({
  directory: id,
  metadata: { id, title: id, started_at: '2026-12-08T23:30:00Z', ended_at: null, status: 'ended', summary_cursor: 0 },
  entries: [], summaries: [],
});
const hello = (): Hello => ({
  protocol: 1, configuration: clone(initial.configuration),
  snapshot: { ...clone(initial), sequence: 0, session_id: 's1', state: 'recording', mode: 'meeting', active: true, meeting: meeting('m1') },
});
function event<K extends BackendEventName>(seq: number, name: K, payload: BackendPayloads[K], session: string | null = 's1') {
  return { seq, type: 'event', name, data: { type: 'event', seq, name, session_id: session, payload } } as BackendEventEnvelope;
}
const message = (id: number, status: string, text: string): ChatMessage =>
  ({ id, status, text, role: 'assistant', request_id: 'q', model: '', created_at: '', through_entry: 0, error: '' });
const summary: SummaryEntry = {
  id: 10, text: '已保存的总结', first_entry: 1, last_entry: 1, start_seconds: 0, end_seconds: 1, model: '', created_at: '',
};
const featureChecks = import.meta.glob<{ runChecks: () => string[] | Promise<string[]> }>('../features/*/checks.ts', { eager: true });

export async function runChecks() {
  const results: string[] = [];
  let model = loadHello(initial, hello());
  const sentence = { id: 1, source_key: 'sentence-1', text: '一句完整的语义确认文本。', start_seconds: 0, end_seconds: 1 };
  model = applyEvent(model, event(1, 'transcript', sentence));
  model = applyEvent(model, event(1, 'transcript', sentence));
  model = applyEvent(model, event(2, 'transcript', { ...sentence, id: 2 }, 'old-session'));
  check(model.meeting?.entries.length === 1, '重复事件或旧会话污染历史');
  check(model.meeting?.entries[0].text === sentence.text, '排版改变了语义段');
  model = applyEvent(model, { seq: 3, type: 'disconnected', message: '后端已断开' });
  model = applyEvent(model, event(3, 'state', { active: true, state: 'recording', mode: 'meeting' }));
  check(!model.connected && !model.active && model.sequence === 3, '断开通知未参与去重');
  model = applyEvent(model, event(4, 'captions.reset', null, 's2'));
  model = applyEvent(model, event(5, 'captions', { confirmed: [], pending: { key: 'new', text: '新字幕', start_seconds: 0 } }, 's2'));
  check(model.session_id === 's2' && model.pending?.text === '新字幕' && model.captions.length === 0, 'preparing 之前的字幕重置被旧会话过滤');
  model = applyEvent(model, event(6, 'state', { state: 'idle', mode: 'idle', active: false }, null));
  check(model.session_id === null, '空闲快照保留了旧会话 ID');
  const finished = applyEvent(model, event(model.sequence + 1, 'finished', null, model.session_id));
  check(finished.finishedSession === model.session_id, '结束事件未记录当前会话');
  const staleFinished = applyEvent(model, event(model.sequence + 1, 'finished', null, 'older-session'));
  check(staleFinished.finishedSession !== 'older-session', '旧会话结束事件污染了自检完成状态');
  results.push('语义段、旧会话过滤、断开去重和新会话字幕重置');
  const chat = loadChat({ ...model, chat: [message(2, 'completed', '最终回答')] }, { meeting_id: 'm1', messages: [message(2, 'pending', '')] });
  check(chat.chat[0].text === '最终回答', '迟到 pending 覆盖了最终回答');
  check(loadChat(chat, { meeting_id: 'other', messages: [message(3, 'completed', '另一场会议')] }) === chat, '跨会议聊天污染');
  results.push('问答会议归属和终态保护');
  const context = { ...initial.chat_context, status: 'compressed', summary: '早期问答摘要', revision: 2 };
  const preview = { meeting_id: 'm1', request_id: 'q', text: '预览', revision: 2 };
  const pending = message(2, 'pending', '');
  let projectedChat = loadChat(model, { meeting_id: 'm1', messages: [pending], context, preview, activity_request_id: 'q', activity: '正在回答' });
  check(projectedChat.chat_context === context && projectedChat.chat_preview === preview && projectedChat.chat_activity === '正在回答', 'chat.list 未恢复上下文、预览和活动');
  projectedChat = loadChat(projectedChat, { meeting_id: 'm1', messages: [pending], context: { ...context, revision: 1 }, preview: { ...preview, revision: 1 } });
  check(projectedChat.chat_context === context && projectedChat.chat_preview === preview && projectedChat.chat_activity === '正在回答', '迟到的 chat.list 覆盖更新的问答状态');
  for (const invalid of [{ ...preview, meeting_id: 'other' }, { ...preview, request_id: 'other' }, { ...preview, revision: 1 }]) {
    projectedChat = applyEvent(projectedChat, event(projectedChat.sequence + 1, 'chat.preview', invalid));
    check(projectedChat.chat_preview === preview, '无关或旧修订预览覆盖了当前回答');
  }
  const newerPreview = { ...preview, text: '更新预览', revision: 3 };
  projectedChat = applyEvent(projectedChat, event(projectedChat.sequence + 1, 'chat.preview', newerPreview));
  check(projectedChat.chat_preview === newerPreview, '有效流式预览未投影');
  const updatedContext = { ...context, revision: 3 };
  for (const status of ['completed', 'failed', 'cancelled', 'interrupted']) {
    const settled = applyEvent(projectedChat, event(projectedChat.sequence + 1, 'chat.updated', { meeting_id: 'm1', messages: [message(2, status, '最终回答')], context: updatedContext, preview: newerPreview }));
    check(settled.chat_context === updatedContext && settled.chat_preview === null && settled.chat_activity === '', '回答结束后未更新上下文或清除预览：' + status);
    const late = loadChat(settled, { meeting_id: 'm1', messages: [pending], preview: newerPreview });
    check(late.chat_preview === null && late.chat[0].status === status, '终态之后恢复了已结束的预览');
  }
  check(applyEvent(projectedChat, { seq: projectedChat.sequence + 1, type: 'disconnected', message: '已断开' }).chat_preview === null, '断开连接未清除预览');
  const switched = loadMeeting(projectedChat, meeting('other'));
  check(switched.chat_preview === null && switched.chat_context.revision === 0 && switched.chat.length === 0 && switched.chat_activity === '', '切换会议未清除旧问答状态');
  results.push('问答上下文修订、预览恢复、会议和请求过滤、四种终态及断开清理');
  const captionModel: Parameters<typeof compact>[0] = { configuration: { appearance: 'dark', captions: { enabled: true, display_mode: 'bilingual', target_language: 'en' } }, translation_units: [{ key: 'u1', text: '修订原文', source_language: 'zh', pending: false, start_seconds: 0 }], translations: [{ key: 'u1', source_text: '旧原文', target_language: 'en', state: 'ready', text: 'stale', pending: false, start_seconds: 0, generation: 1, error: '' }] };
  check(compact(captionModel)?.join('|') === '修订原文|翻译中…', '字幕显示了修订前的译文');
  captionModel.configuration.captions.display_mode = 'translated';
  check(compact(captionModel)?.join('|') === '翻译中…', '仅译文模式回退了原文');
  captionModel.translations[0].source_text = '修订原文'; captionModel.translations[0].target_language = 'ja';
  check(compact(captionModel)?.join('|') === '翻译中…', '切换语言显示了旧结果');
  const groups = meetingGroups([{ directory: 'm1', title: 'HELLO', status: 'ended', started_at: '2026-12-08T23:30:00Z', ended_at: '2026-12-08T23:40:00Z' }], 'hello', 'M1', false, new Date('2026-12-09T01:00:00Z'));
  check(groups[0]?.key === '今天' && groups[0].rows[0].detail === '07:30 · 10 分钟' && groups[0].rows[0].current, '会议分组、搜索或时间投影不一致');
  results.push('译文修订、语言切换、仅译文占位和 UTC+8 会议分组');

  let receive: (value: BackendEventEnvelope) => void = () => {};
  const order: string[] = [];
  let currentHello = hello(), sourceReply: ReturnType<typeof deferred<AudioSourceState>> | undefined;
  let chatReply: ReturnType<typeof deferred<ChatConversation>> | undefined, snapshotReply: ReturnType<typeof deferred<Snapshot>> | undefined;
  let seq = 2;
  const client: DesktopClient = {
    async listen<T>(name: string, handler: (value: T) => void) { order.push(name); receive = value => handler(value as T); return () => { order.push('unlisten'); }; },
    async backend_subscribe() {
      order.push('backend_subscribe');
      receive(event(2, 'transcript', sentence));
      return { connected: true, hello: clone(currentHello), events: [
        event(1, 'state', { active: true, mode: 'meeting', state: 'recording' }), event(2, 'transcript', sentence),
      ] };
    },
    async backend_connect() { return clone(currentHello); },
    async backend_call<M extends BackendMethod>(method: M, ..._args: {} extends BackendParams<M> ? [BackendParams<M>?] : [BackendParams<M>]) {
      if (method === 'devices.list') throw new Error('首屏初始化不应枚举设备');
      let response: unknown = [];
      if (method === 'session.source' && sourceReply) response = await sourceReply.promise;
      if (method === 'chat.list') response = await (chatReply?.promise ?? Promise.resolve({ meeting_id: currentHello.snapshot.meeting?.metadata.id, messages: [] }));
      if (method === 'snapshot') response = await (snapshotReply?.promise ?? Promise.resolve(currentHello.snapshot));
      if (method === 'meetings.open') {
        currentHello.snapshot.meeting = meeting('m2');
        receive(event(++seq, 'meeting.loaded', currentHello.snapshot.meeting));
        response = clone(currentHello.snapshot.meeting);
      }
      return response as BackendResult<M>;
    },
  };
  const state = new DesktopState('dark', client);
  await state.start();
  check(order[0] === 'backend-event' && order[1] === 'backend_subscribe', '订阅前未注册监听');
  check(state.value.meeting?.entries.length === 1, '订阅期间的事件丢失或重复');
  check(state.value.connectionReady && state.value.meetingsReady, '首屏未在设备枚举之前就绪');
  results.push('监听先于订阅、订阅期间缓存与重叠去重');
  state.patch({ backendSequence: 50, sequence: 20 }); seq = 20;
  currentHello = hello(); currentHello.snapshot.session_id = 's2';
  await state.connect(true);
  check(state.value.backendSequence === 0 && state.value.sequence === 20, '重连没有重置后台顺序号或重置了传输顺序号');
  receive(event(++seq, 'transcript', sentence, 's2'));
  check(state.value.meeting?.entries.length === 1, '重连后的首个识别结果被旧快照顺序号丢弃');
  sourceReply = deferred<AudioSourceState>();
  const changingSource = state.setSource('system');
  receive(event(++seq, 'session.source', { source: 'microphone', switching: false }, 's2'));
  sourceReply.resolve({ source: 'system', switching: true }); await changingSource;
  check(state.value.audio_source.source === 'microphone' && !state.value.sourceSending, '迟到的音源响应覆盖了确认事件');
  results.push('重连顺序号和音源确认事件优先');
  chatReply = deferred<ChatConversation>(); const oldChat = state.refreshChat();
  state.patch({ active: false });
  const opening = state.open({ directory: 'm2' });
  chatReply.resolve({ meeting_id: 'm1', messages: [message(99, 'completed', '旧会议回答')] });
  const [, opened] = await Promise.all([oldChat, opening]); chatReply = undefined;
  check(opened && await state.open({ directory: 'm2' }), '成功打开或重复打开当前会议未返回 true');
  check(state.value.meeting?.metadata.id === 'm2' && state.value.chat.length === 0, '切换会议后混入了迟到的聊天响应');
  state.update({ ...state.value, meeting: meeting('m1') });
  snapshotReply = deferred<Snapshot>(); receive(event(++seq, 'summary.summary', summary, 's2'));
  state.update({ ...state.value, meeting: meeting('m2') });
  snapshotReply.resolve({ ...currentHello.snapshot, sequence: seq, meeting: { ...meeting('m1'), summaries: [summary] } });
  await snapshotReply.promise; await Promise.resolve();
  check(state.value.meeting?.metadata.id === 'm2' && state.value.meeting?.summaries.length === 0, '切换会议后混入了迟到的总结');
  const names: string[] = [];
  const stop = [
    subscribeEvent('summary.busy', (busy, raw) => { check(busy && raw.name === 'summary.busy', '总结事件丢失原始载荷'); names.push(raw.name); }),
    subscribeEvent('summary.error', (message, raw) => { check(message === state.value.summary_state, '总结错误载荷不一致'); names.push(raw.name); }),
    subscribeEvent('summary.export', (message, raw) => { check(message === '写入失败', '导出错误载荷不一致'); names.push(raw.name); }),
    subscribeEvent('summary.summary', (entry, raw) => { check(entry.id === summary.id, '总结条目载荷不一致'); names.push(raw.name); }),
    subscribeEvent('notes.changed', (change, raw) => { check(change.action === 'from_chat', '笔记事件载荷不一致'); names.push(raw.name); }),
    subscribeEvent('chat.preview', (preview, raw) => { check(preview.revision === 1, '流式预览载荷不一致'); names.push(raw.name); }),
    subscribeEvent('models.download', (download, raw) => { check(download.current === 1, '模型下载载荷不一致'); names.push(raw.name); }),
    subscribeEvent('disconnected', event => { check(event.message === '已断开', '断开事件载荷不一致'); names.push(event.type); }),
    subscribeEvent('connected', event => { check(event.hello.protocol === 1, '连接事件载荷不一致'); names.push(event.type); }),
  ];
  const busyEvent = event(++seq, 'summary.busy', true);
  receive(busyEvent); receive(busyEvent);
  check(state.value.summary_busy && state.value.summary_state === '正在总结…', '总结忙碌事件未投影');
  receive(event(++seq, 'summary.error', '总结失败'));
  receive(event(++seq, 'summary.export', '写入失败'));
  check(state.value.summary_state === '总结失败' && state.value.meeting?.export_error === '写入失败', '总结和导出错误未投影');
  currentHello.snapshot.meeting = { ...meeting('m2'), summaries: [summary] };
  const saved = { ...currentHello.snapshot, sequence: seq + 1, summary_state: '总结已保存' };
  snapshotReply = deferred<Snapshot>();
  receive(event(++seq, 'summary.summary', summary));
  receive(event(++seq, 'summary.error', '随后一次总结失败'));
  snapshotReply.resolve(saved);
  await snapshotReply.promise; await Promise.resolve(); await Promise.resolve();
  snapshotReply = undefined;
  check(state.value.meeting?.summaries[0]?.id === summary.id && state.value.summary_state === '随后一次总结失败', '总结快照丢失已保存条目或覆盖了更新的错误');
  receive(event(++seq, 'meeting.recording', { meeting_id: 'm2', recording_path: 'm2/recording.wav' }));
  receive(event(++seq, 'meeting.recording', { meeting_id: 'm1', recording_path: 'm1/recording.wav' }));
  check(state.value.meeting?.recording_path === 'm2/recording.wav', '录音路径跨会议污染');
  state.selectDevice('microphone', 'sample-mic'); state.selectDevice('system', 'sample-speaker');
  check(state.value.selectedDevices.microphone_id === 'sample-mic' && state.value.selectedDevices.system_id === 'sample-speaker', '设备选择未共享');
  const note = event(++seq, 'notes.changed', { action: 'from_chat' });
  receive(note); receive(note);
  receive(event(++seq, 'chat.preview', { meeting_id: 'm2', request_id: 'q', text: '回答', revision: 1 }));
  receive(event(++seq, 'models.download', { state: 'downloading', message: '', current: 1, total: 2 }));
  receive({ type: 'disconnected', seq: ++seq, message: '已断开' });
  receive({ type: 'connected', seq: ++seq, hello: currentHello });
  stop.forEach(unsubscribe => unsubscribe());
  receive(event(++seq, 'notes.changed', { action: 'from_chat' }));
  check(names.join(',') === 'summary.busy,summary.error,summary.export,summary.summary,summary.error,notes.changed,chat.preview,models.download,disconnected,connected',
    '事件名称、去重、连接事件或取消订阅行为不一致');
  results.push('原名事件广播、连接事件、总结状态和录音路径归属');

  state.dispose(); check(order.includes('unlisten'), '监听未释放');
  results.push('异步聊天与总结快照的会议切换保护');

  const openReplies = [deferred<MeetingData>(), deferred<MeetingData>(), deferred<MeetingData>()];
  const openChatReply = deferred<ChatConversation>();
  const openingState: DesktopState = new DesktopState('light', {
    ...client,
    async backend_call<M extends BackendMethod>(method: M, ..._args: {} extends BackendParams<M> ? [BackendParams<M>?] : [BackendParams<M>]): Promise<BackendResult<M>> {
      if (method === 'meetings.open') return await openReplies.shift()!.promise as BackendResult<M>;
      if (method === 'chat.list' && openingState.value.meeting?.metadata.id === 'm3') return await openChatReply.promise as BackendResult<M>;
      return { meeting_id: openingState.value.meeting?.metadata.id, messages: [] } as BackendResult<M>;
    },
  });
  const [firstReply, secondReply, thirdReply] = openReplies;
  const firstOpen = openingState.open({ directory: 'm1' });
  const secondOpen = openingState.open({ directory: 'm2' });
  secondReply.resolve(meeting('m2')); check(await secondOpen, '最新打开请求未成功');
  firstReply.resolve(meeting('m1')); check(!await firstOpen && openingState.value.meeting?.metadata.id === 'm2', '被抢占的打开请求未返回 false 或覆盖了当前会议');
  const thirdOpen = openingState.open({ directory: 'm3' });
  thirdReply.resolve(meeting('m3')); await Promise.resolve(); await Promise.resolve();
  check(openingState.value.meeting?.metadata.id === 'm3', '打开会议后未开始刷新问答');
  check(await openingState.open({ directory: 'm3' }), '当前会议的更新打开请求未返回 true');
  openChatReply.resolve({ meeting_id: 'm3', messages: [] });
  check(!await thirdOpen, '问答刷新期间被抢占的打开请求仍返回 true');
  openingState.dispose();
  results.push('打开会议返回值及 RPC 和问答刷新期间的抢占保护');

  const tick = String.fromCharCode(96), fence = tick.repeat(3);
  const sample = ['## 会议结论', '', '**准确率**与 *时延*，行内公式 $x_i^2$，另一种 \\(a+b\\)。', '', '\\[', '\\frac{1}{n}\\sum_{i=1}^{n}x_i', '\\]', '', '- 第一项', '  - 嵌套项', '- [x] 已确认', '', '| 指标 | 数值 |', '| --- | --- |', '| 时延 | 1 秒 |', '', tick + '\\(code\\)' + tick + ' 和 ' + tick + '$raw$' + tick + ' 保留为代码。', '', fence + 'text', '\\[not math\\]', fence].join('\n');
  const html = renderMarkdown(sample);
  check((html.match(/class="formula/g) ?? []).length === 3, 'WinUI 样例公式数量不正确');
  check(html.includes('<table>') && html.includes('☑ 已确认') && html.includes('<ul>'), 'WinUI 样例表格、任务列表或列表缺失');
  check(html.includes('<code>\\(code\\)</code>') && html.includes('\\[not math\\]'), '代码内容被改成了公式');
  const literal = tick + '\\(x\\)' + tick + ' \\\\(x\\) \\(unclosed';
  check(normalizeMath(literal) === literal, '代码、转义或未闭合分隔符被修改');
  const copied = formatClipboard('正文 $ x_i^2 $ 和 \\(a+b\\)。\n\n$$\n E=mc^2 \n$$\n\n\\[c+d\\]\n\n' + fence + 'latex\nz=1\n' + fence + '\n\n' + tick + '$raw$' + tick + '\n\n' + fence + 'text\n$x$\n' + fence);
  check(copied.includes('$x_i^2$') && copied.includes('$a+b$') && copied.includes('$$\nE=mc^2\n$$') && copied.includes('$$\nc+d\n$$') && copied.includes('$$\nz=1\n$$'), '完整复制的公式定界符不一致');
  check(copied.includes(tick + '$raw$' + tick) && copied.includes(fence + 'text\n$x$\n' + fence), '复制改变了代码块');
  for (const formula of ['E=mc^2', '\\frac{a+b}{c_d}', '\\sum_{i=1}^{n} x_i', '\\int_0^\\infty e^{-x}\\,dx=1', '\\begin{pmatrix}a&b\\\\c&d\\end{pmatrix}', '\\begin{aligned}a&=b+c\\\\d&=e-f\\end{aligned}']) check(renderMarkdown('$$\n' + formula + '\n$$').includes('katex-html'), '公式未成功排版：' + formula);
  const unsafe = renderMarkdown('<script>alert(1)</script>\n\n![远程图片](https://example.com/a.png)\n\n[文件](file:///C:/test.txt)');
  check(!unsafe.includes('<script>') && !unsafe.includes('<img') && !unsafe.includes('href="file:'), 'Markdown 生成了活动 HTML、远程图像或文件链接');
  check(renderMarkdown('$$\n\\invalidcommand{\n$$').includes('$$\n\\invalidcommand{\n$$'), '无效公式未保留 LaTeX');
  results.push('WinUI Markdown 样例、六类公式、公式复制和 HTML/图像/链接限制');
  const views = createViewState();
  const visited: MainView[] = [];
  const unwatch = views.subscribe(() => visited.push(views.snapshot()));
  views.show('chat'); views.back(); views.toggleSettings(); views.show('profiles');
  check(describeView(views.snapshot()).backLabel === '返回 AI 连接' && describeView(views.snapshot()).windowTitle === '言川 · API 配置', 'API 配置的标题或返回文案不正确');
  views.back(); views.back(); unwatch(); views.show('chat');
  check(visited.join(',') === 'chat,meeting,settings,profiles,settings,meeting', '主视图顺序或返回目标不正确');
  results.push('四种主视图、标题和返回行为');

  const startup: StartupInfo = { theme: 'light', verify_startup: false, verify_exit: false, verify_pcm: null, version: '0.1.0' };
  const desktop = new DesktopState('light');
  desktop.patch({ connected: true, meeting: { ...meeting('m2'), recording_path: 'm2/recording.wav', export_error: '写入失败' } });
  const renderMain = (initialView: MainView) => renderToStaticMarkup(createElement(Main, { initialView, startup, desktop }));
  const workspace = renderMain('meeting');
  for (const label of ['自动总结 · 每 5 分钟', '复制会议全部内容', '打开记录目录', '在文件夹中显示录音', '复制全部转写', '立即总结', '复制全部总结', '重试导出', '新建笔记', '整理笔记分组', '导入录音']) {
    check(workspace.includes(label), '会议页缺少插槽：' + label);
  }
  const chatView = renderMain('chat');
  check(chatView.includes('aria-label="会议问答"') && chatView.includes('返回会议记录') && !chatView.includes('transcript-card'), '问答未替换主工作区');
  const settingsView = renderMain('settings');
  check(settingsView.includes('外观与窗口') && settingsView.includes('AI 连接') && renderMain('profiles').includes('返回 AI 连接'), '设置或配置子视图未挂载');
  desktop.setSummaryState('暂无未总结的新内容');
  check(renderMain('meeting').includes('<span>暂无未总结的新内容</span>'), '无新内容的总结状态未显示在底栏');
  check(workspace.includes('录制或导入后，每 5 分钟自动总结新增内容；也可以点「立即总结」。'), '自动总结开启时空状态提示错误');
  desktop.patch({ configuration: { ...desktop.value.configuration, interval_minutes: 10 } });
  check(renderMain('meeting').includes('每 10 分钟自动总结新增内容'), '总结间隔变更后空状态提示未更新');
  desktop.patch({ configuration: { ...desktop.value.configuration, automatic_summary: false } });
  check(renderMain('meeting').includes('自动总结已关闭，有转写内容后可点「立即总结」。'), '自动总结关闭时空状态提示错误');
  results.push('立即总结无新内容的底栏状态和自动总结空状态');
  const caption = renderToStaticMarkup(createElement(Caption, { startup }));
  check(caption.includes('aria-label="翻译设置"') && caption.indexOf('翻译设置') < caption.indexOf('展开历史'), '字幕底栏翻译插槽位置不一致');
  check(!captionWindowExpanded(false, false) && captionWindowExpanded(false, true) && captionWindowExpanded(true, true) && captionWindowExpanded(true, false), '翻译设置开关或历史展开的窗口高度错误');
  results.push('字幕翻译设置开关与历史展开的窗口高度投影');
  const flyoutProps = { label: '问答选项', trigger: '选项', children: () => '内容' };
  const defaultFlyout = renderToStaticMarkup(createElement(Flyout, flyoutProps));
  const topFlyout = renderToStaticMarkup(createElement(Flyout, { ...flyoutProps, placement: 'top' }));
  check(defaultFlyout.includes('ui-flyout-bottom') && topFlyout.includes('ui-flyout-top'), '浮层默认方向或向上方向未传入样式');
  check(/\.ui-flyout-content\s*\{[^}]*top:\s*calc\(100% \+ 4px\)/.test(styles) && /\.ui-flyout-top \.ui-flyout-content\s*\{[^}]*top:\s*auto;\s*bottom:\s*calc\(100% \+ 4px\)/.test(styles), '浮层方向样式未正确定位');
  results.push('浮层默认向下和可选向上定位');
  const history = renderToStaticMarkup(createElement(HistoryMeetingActions, {
    item: { ...meeting('m2').metadata, directory: 'm2' }, current: true, connected: true, locked: false,
    closeMenu: () => {}, openMeeting: async () => true,
  }));
  check(history.includes('打开记录目录') && history.includes('复制全部内容'), '历史菜单缺少操作');
  const icon = renderToStaticMarkup(createElement(IconButton, { label: '打开文件', glyph: '' }));
  check(icon.includes('title="打开文件"') && icon.includes('aria-label="打开文件"'), '图标按钮缺少无障碍名称');
  results.push('四视图、会议和字幕插槽渲染及图标按钮无障碍名称');

  for (const module of Object.values(featureChecks)) results.push(...await module.runChecks());
  return results;
}
