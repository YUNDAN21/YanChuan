import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { Main } from '../App';
import { fieldOffset, storedOffset } from '../features/corrections/selection';
import Caption from '../Caption';
import { HistoryMeetingActions } from '../features/notes-export';
import { applyEvent, initial, loadChat, loadHello, loadMeeting, mergeSnapshot, time } from '../model';
import type { BackendMethod, BackendParams, BackendResult } from '../protocol/client';
import type { BackendEventEnvelope, BackendEventName, BackendPayloads, BackendSubscription } from '../protocol/events';
import type { AudioSourceState, CaptionState, ChatConversation, ChatMessage, Configuration, DeviceInfo, Hello, MeetingData, MeetingItem, Snapshot, StartupInfo, SummaryEntry } from '../protocol/types';
import { stopForExit } from '../state/exit';
import { subscribeEvent } from '../state/events';
import { createViewState, describeView, type MainView } from '../state/view';
import { IconButton } from '../ui/IconButton';
import { Flyout } from '../ui/Flyout';
import { Modal } from '../ui/Modal';
import { cleanEdit, effectiveGroup, roster, speakerLabel } from '../features/speakers/speakers';
import { captionWindowExpanded, captionTail, latestPublisher, compact, meetingGroups } from '../state/projections';
import styles from '../App.css?raw';
import { DesktopState, type DesktopClient } from '../state/desktop';
import { formatClipboard, normalizeMath, renderMarkdown } from '../Markdown';
import { diagnosticFields } from '../uiDiagnostics';
import { createBrowserMock } from './browserMock';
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
  snapshot: { sequence: 0, session_id: 's1', state: 'recording', mode: 'meeting', active: true, meeting: meeting('m1'),
    summary_busy: false, summary_state: initial.summary_state, captions: [], pending: null },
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
  let activity = { active: true, connected: true, session_id: 'original', state: 'recording' };
  let stops = 0;
  const confirmStop = (id: string) => stopForExit(id, () => activity, () => () => {}, async () => {
    stops++;
    activity = { ...activity, active: false, state: 'ended' };
  }, 100);
  const stale = await confirmStop('other').then(() => false, () => true);
  check(stale && !stops, '过期的退出确认停止了其他会议');
  await confirmStop('original');
  check(stops === 1, '确认退出后没有等待本次录制停止');
  activity = { ...activity, connected: false };
  check(await confirmStop('original').then(() => false, () => true), '服务断开后误判为已保存');
  results.push('退出确认与会议归属');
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
  const bulk = Array.from({ length: 1000 }, (_, index) => message(index + 1, 'completed', String(index + 1)));
  const merged = loadChat(loadChat(model, { meeting_id: 'm1', messages: [bulk[999]] }), {
    meeting_id: 'm1', messages: [...bulk, message(999, 'pending', ''), { ...bulk[0], request_id: 'foreign', text: '错配' }],
  });
  check(merged.chat.length === 1000 && merged.chat.every((m, i) => m.id === i + 1 && m.text === String(i + 1)), '问答初装与迟到更新丢失、错序或覆盖终态');
  const loaded = loadMeeting(model, meeting('m1'));
  const nextSummary = { ...summary, id: 1, meeting_id: 'm1' };
  const appended = applyEvent(loaded, event(loaded.sequence + 1, 'summary.summary', nextSummary));
  const repeated = applyEvent(appended, event(appended.sequence + 1, 'summary.summary', nextSummary));
  const foreign = applyEvent(repeated, event(repeated.sequence + 1, 'summary.summary', { ...nextSummary, meeting_id: 'other', id: 2, first_entry: 2, last_entry: 2 }));
  check(foreign.meeting?.summaries.length === 1 && foreign.meeting.metadata.summary_cursor === 1 && foreign.meeting.entries === loaded.meeting?.entries, '连续总结重复写入或跨会议覆盖');
  results.push('千条问答乱序合并与总结增量的重复、跨会话隔离');
  const switched = loadMeeting(projectedChat, meeting('other'));
  check(switched.chat_preview === null && switched.chat_context.revision === 0 && switched.chat.length === 0 && switched.chat_activity === '', '切换会议未清除旧问答状态');
  results.push('问答上下文修订、预览恢复、会议和请求过滤、四种终态及断开清理');
  const captionModel: Parameters<typeof compact>[0] = { configuration: { appearance: 'dark', captions: { enabled: true, display_mode: 'bilingual', target_language: 'en' } }, translation_units: [{ key: 'u1', text: '修订原文', source_language: 'zh', pending: false, start_seconds: 0 }], translations: [{ key: 'u1', source_text: '旧原文', target_language: 'en', state: 'ready', text: 'stale', pending: false, start_seconds: 0, generation: 1, error: '' }] };
  const sizes: number[] = [];
  for (const count of [100, 1000, 10000]) {
    const units = Array.from({ length: count }, (_, i) => ({ ...captionModel.translation_units[0], key: String(i) }));
    const data = { captions: units, translation_units: units,
      translations: units.map(({ key }) => ({ ...captionModel.translations[0], key })) };
    const tail = captionTail(data);
    sizes.push(new TextEncoder().encode(JSON.stringify(tail)).length);
    check(tail.captions.length === 2 && tail.translations.length === 2 &&
      tail.translations[1].key === String(count - 1) && captionTail(data, true).captions.length === count,
      '收起字幕传输了历史数据或展开时缺少原文');
  }
  const gate = deferred<void>(), delivered: number[] = [];
  const submit = latestPublisher(async (item: { revision: number }) => {
    delivered.push(item.revision);
    await gate.promise;
  }, error => { throw error; });
  const firstFrame = submit({ revision: 1 });
  for (let revision = 2; revision <= 100; revision++) void submit({ revision });
  check(delivered.join() === '1', '字幕发送并发超过一个请求');
  gate.resolve();
  await firstFrame;
  check(delivered.join() === '1,100' && sizes[2] - sizes[0] < 64, '字幕积压或传输量随历史增长');
  results.push('收起字幕 100、1000、10000 句末帧字节数 ' + sizes.join('、') + '，最多一个请求在途');
  check(compact(captionModel)?.join('|') === '修订原文|未提交翻译', '字幕显示了修订前的译文');
  captionModel.configuration.captions.display_mode = 'translated';
  check(compact(captionModel)?.join('|') === '未提交翻译', '仅译文模式回退了原文');
  captionModel.translations[0].source_text = '修订原文'; captionModel.translations[0].target_language = 'ja';
  check(compact(captionModel)?.join('|') === '未提交翻译', '切换语言显示了旧结果');
  captionModel.translations[0].target_language = 'en';
  for (const [state, label] of [['queued', '等待翻译'], ['running', '翻译中…'], ['error', '翻译失败'], ['skipped', '已跳过']]) {
    captionModel.translations[0].state = state;
    check(compact(captionModel)?.join('') === label, '字幕翻译进度不符 ' + state);
  }
  captionModel.translations[0].state = 'ready';
  check(compact({ ...captionModel, translations: [], translation_state: '请为字幕翻译选择 HTTP API 配置' })?.join('') === '翻译服务不可用', '没有端点却显示翻译中');
  const groups = meetingGroups([{ directory: 'm1', title: 'HELLO', status: 'ended', started_at: '2026-12-08T23:30:00Z', ended_at: '2026-12-08T23:40:00Z' }], 'hello', 'M1', false, new Date('2026-12-09T01:00:00Z'));
  check(groups[0]?.key === '今天' && groups[0].rows[0].detail === '07:30 · 10 分钟' && groups[0].rows[0].current, '会议分组、搜索或时间投影不一致');
  results.push('译文修订、语言切换、仅译文占位和 UTC+8 会议分组');

  const pendingUnit = { ...captionModel.translation_units[0], key: 'pending:0', pending: true };
  const pendingResult = { ...captionModel.translations[0], key: pendingUnit.key, pending: true, target_language: 'en', text: '初译' };
  let captions = loadHello(initial, hello());
  captions = { ...captions, configuration: { ...captions.configuration, captions: captionModel.configuration.captions } };
  captions = applyEvent(captions, event(1, 'translation.units', { removed: [], units: [pendingUnit] }));
  captions = applyEvent(captions, event(2, 'translation', pendingResult));
  captions = applyEvent(captions, event(3, 'translation', { ...pendingResult, generation: 2, text: '修订译文' }));
  captions = applyEvent(captions, event(4, 'translation', pendingResult));
  check(compact(captions)?.join('') === '修订译文', '旧代次译文覆盖了修订');
  captions = applyEvent(captions, event(5, 'translation.units', { removed: [pendingUnit.key], units: [] }));
  captions = applyEvent(captions, event(6, 'translation.units', { removed: [], units: [pendingUnit] }));
  check(compact(captions)?.join('') === '未提交翻译', '复用暂定键时重现已删除的译文');
  captions = applyEvent(captions, event(7, 'translation.units', { removed: [pendingUnit.key], units: [{ ...pendingUnit, key: '1:1:0', pending: false }] }));
  captions = applyEvent(captions, event(8, 'translation', { ...pendingResult, key: '1:1:0', pending: false, text: '确认' }));
  check(compact(captions)?.join('') === '确认' && captions.translation_units.length === 1, '暂定转确认后遗漏或重复');
  const confirmedResult = captions.translations[0];
  captions = applyEvent(captions, event(9, 'translation.reset', 3));
  captions = mergeSnapshot(captions, { ...hello().snapshot, translation_units: captions.translation_units, translations: [] });
  captions = applyEvent(captions, event(10, 'translation', { ...confirmedResult, generation: 2 }));
  check(!captions.translations.length, '刷新快照后接收了旧配置的迟到结果');
  captions = applyEvent(captions, event(11, 'translation.progress', { ...confirmedResult, generation: 3, text: '', state: 'queued' }));
  check(compact(captions)?.join('') === '等待翻译', '新配置的任务未显示排队状态');
  captions = applyEvent(captions, event(12, 'translation.progress', { ...confirmedResult, generation: 3, text: '', state: 'running' }));
  check(compact(captions)?.join('') === '翻译中…', '执行中的翻译没有更新');
  captions = applyEvent(captions, event(13, 'translation.paused', 4));
  captions = applyEvent(captions, event(14, 'translation', { ...confirmedResult, generation: 3 }));
  check(!captions.translations.length, '关窗后旧请求仍在显示');
  captions = applyEvent(captions, event(15, 'meeting.loaded', meeting('other'), 's3'));
  check(!captions.translations.length && !captions.translation_units.length, '新会话载入时短暂沿用旧译文');
  results.push('字幕代次、暂定键复用、确认和会话交接');

  const rosterNames = roster('小宁，林老师\n嘉宾 A');
  check(rosterNames.join('|') === '小宁|林老师|嘉宾 A', '换行和分隔符未正确解析名单');
  for (const input of ['王老师、王老师', 'A,a', '非法<名字>', '  ... ']) {
    let rejected = false;
    try { roster(input); } catch { rejected = true; }
    check(rejected, '无效或重复参会人没有被拦截');
  }
  const speakerHello = hello();
  const settings = { revision: 0, participants: rosterNames, bindings: {}, overrides: {} };
  speakerHello.snapshot.meeting!.speakers = { settings, turns: {} };
  let withNames = loadHello(initial, speakerHello);
  for (const id of [1, 2, 3]) withNames = applyEvent(withNames, event(id, 'transcript', { ...sentence, id, speaker_id: id === 2 ? 2 : 1 }));
  const labels = () => withNames.meeting!.entries.map(item => speakerLabel(withNames.meeting!.speakers, item.id)).join('/');
  check(labels() === '发言人 1/发言人 2/发言人 1', '未绑定时应保留匿名编号');
  const updateNames = (seq: number, meeting_id: string, revision: number, bindings: Record<number, string>, overrides: Record<number, number> = {}) => {
    const speakers = { settings: { ...settings, revision, bindings, overrides }, turns: withNames.meeting!.speakers!.turns };
    withNames = applyEvent(withNames, event(seq, 'meeting.speakers', { meeting_id, speakers }));
  };
  updateNames(4, 'm1', 1, { 1: '小宁', 2: '林老师' });
  check(labels() === '小宁/林老师/小宁', '同一发言人的所有发言应一起更新');
  updateNames(5, 'old', 2, {});
  updateNames(6, 'm1', 0, {});
  check(labels() === '小宁/林老师/小宁', '过期或其他会议的名单覆盖了绑定');
  updateNames(7, 'm1', 2, { 1: '林老师' }, { 3: 2 });
  check(labels() === '林老师/发言人 2/发言人 2', '改绑、解绑或单条纠错失败');
  const assigned = withNames.meeting!.speakers!;
  let removed = false;
  try { cleanEdit(assigned.turns, assigned.settings, '小宁'); } catch { removed = true; }
  check(removed && withNames.meeting!.entries.every(row => row.text === sentence.text), '绑定应保护已用姓名及原始转写');
  results.push('本场发言人名单、匿名、改绑、单条纠错和过期更新');
  const voiceEvent = (seq:number,meeting_id:string,revision:number,name:string,suggestion='') => {
    withNames=applyEvent(withNames,event(seq,'meeting.voice',{meeting_id,revision,entry_id:2,label:{group:2,name,suggestion,manual:false}}));
  };
  voiceEvent(8,'m1',2,'','小宁');
  check(labels().includes('可能是小宁'),'弱匹配应显示建议');
  voiceEvent(9,'m1',2,'小宁');
  voiceEvent(10,'old',2,'旧会议');
  voiceEvent(11,'m1',1,'过期姓名');
  check(labels()==='林老师/小宁 · 自动/发言人 2','实时姓名不应被过期事件覆盖');
  results.push('实时匹配、弱提示和过期标注');
  const statusEvent = (seq: number, generation: number, meeting_id = 'm1') =>
    event(seq, 'meeting.voice.status', { meeting_id, generation, busy: true, status: '正在识别发言人…' });
  const reviewing = applyEvent(withNames, statusEvent(12, 8));
  check(reviewing.voiceProgress?.generation === 8, '未接到发言人识别进度');
  check(applyEvent(reviewing, statusEvent(13, 7)).voiceProgress?.generation === 8, '较早的进度覆盖了当前任务');
  check(!loadMeeting(reviewing, meeting('other')).voiceProgress, '切会遗留发言人识别进度');
  check(!mergeSnapshot(reviewing, { ...hello().snapshot, sequence: 15, meeting: meeting('other') }).voiceProgress,
    '快照切会遗留发言人识别进度');
  const offline = applyEvent(reviewing, { seq: 13, type: 'disconnected', message: '断开' });
  check(!offline.voiceProgress && !applyEvent(offline, statusEvent(14, 9)).voiceProgress, '断连后仍显示发言人识别进度');
  const restarted = loadHello(reviewing, hello());
  check(!restarted.voiceProgress && applyEvent(restarted, statusEvent(15, 1)).voiceProgress?.generation === 1,
    '重连后未接受从头编号的任务');
  results.push('发言人识别进度在切会和断连时清空，重连可接收新任务');
  const reviewed = { ...assigned, labels: {
    1:{group:2,reviewed:true,manual:false,name:'',suggestion:''},
    2:{group:2,reviewed:true,manual:false,name:'',suggestion:''},
    3:{group:1,reviewed:true,manual:false,name:'',suggestion:''},
  }};
  check(!effectiveGroup(reviewed,1).reviewed && effectiveGroup(reviewed,2).reviewed &&
    !effectiveGroup(reviewed,3).reviewed && effectiveGroup(reviewed,3).group===2,
    '原分组、手动改组与会后分组混用');
  const cleared = cleanEdit(reviewed.turns,{...reviewed.settings,bindings:{},overrides:{}},'小宁');
  check(effectiveGroup(reviewed,1,cleared).reviewed && effectiveGroup(reviewed,3,cleared).group===1,
    '解除原绑定后未恢复会后分组');
  results.push('会后分组和原绑定独立，解除后恢复识别结果');

  const editable = hello();
  editable.snapshot.meeting!.edits = {};
  editable.snapshot.meeting!.entries = [sentence];
  const editCaption = { text: sentence.text, key: '1:0', start_seconds: 0, pending: false };
  editable.snapshot.captions = [editCaption];
  const units = ['before', '1:0:0', 'after'].map(key => ({ ...editCaption, key, source_language: 'zh' }));
  editable.snapshot.translation_units = units;
  const oldResult = { ...editCaption, key: units[1].key, source_text: editCaption.text, text: 'before edit', generation: 1,
    state: 'ready', error: '', target_language: 'en' };
  editable.snapshot.translations = [oldResult];
  let corrected = loadHello(initial, editable);
  const patch = {
    meeting_id: 'm1', edit: { entry: { ...sentence, text: '修正后的正文' }, state: { revision: 2, can_undo: true, changed: true } },
    caption: { ...editCaption, text: '修正后的正文' },
    translation: { removed: ['1:0:0'], units: [{ ...units[1], key: '1:0:0@8', text: '修正后的正文' }] },
  };
  corrected = applyEvent(corrected, event(1, 'meeting.edited', { ...patch, meeting_id: 'm2' }));
  corrected = applyEvent(corrected, event(2, 'meeting.edited', patch, 's0'));
  check(corrected.meeting?.entries[0].text === sentence.text, '过期会话或其他会议更改了正文');
  corrected = applyEvent(corrected, event(3, 'meeting.edited', patch));
  corrected = applyEvent(corrected, event(4, 'transcript', sentence));
  corrected = applyEvent(corrected, event(5, 'translation', oldResult));
  corrected = applyEvent(corrected, event(6, 'meeting.edited', { ...patch, edit: {
    entry: sentence, state: { ...patch.edit.state, revision: 1 },
  } }));
  check(corrected.meeting?.entries[0].text === patch.caption.text && corrected.captions[0].text === patch.caption.text &&
    !corrected.translations.length && corrected.translation_units.map(u => u.key).join() === 'before,1:0:0@8,after',
    '正文更正后顺序错乱或旧译文回流');
  results.push('逐处更正、保留字幕顺序、拒绝旧版本与失效译文');
  const multiline = '🎙开场\r\n言川\r\n言川。';
  const second = multiline.lastIndexOf('言川');
  const fieldStart = fieldOffset(multiline, second);
  check(fieldStart === 8 && storedOffset(multiline, fieldStart) === second &&
    multiline.slice(storedOffset(multiline, fieldStart), storedOffset(multiline, fieldStart + 2)) === '言川',
    '换行后的第二处选词未按 UTF-16 对齐');
  results.push('跨行选词保留 UTF-16 位置和原始换行');

  check(time(86399) === '23:59:59' && time(86401) === '24:00:01' && time(133200) === '37:00:00', '长会议时间超过 24 小时后回绕');
  let file = loadHello(initial, hello());
  const metadata = { ...file.meeting!.metadata, status: 'stopped', file_progress: { processed_ms: 20125, total_ms: 65000 } };
  file = applyEvent(file, event(1, 'meeting.status', metadata, 'retired'));
  check(!file.meeting!.metadata.file_progress, '迟到的文件状态写入了当前会议');
  file = applyEvent(file, event(2, 'meeting.status', metadata));
  const detail = meetingGroups([{ ...metadata, directory: 'm1' }], '', 'm1', false)[0].rows[0].detail;
  check(file.meeting!.metadata.status === 'stopped' && detail === '已停止 · 00:00:20.125', '文件历史未显示停止位置');
  const stopped = new DesktopState('light');
  stopped.patch({ connected: true, active: false, mode: 'file', meeting: {
    ...file.meeting!, metadata: { ...metadata, file_progress: { ...metadata.file_progress, committed_chunks: 1 } },
  } });
  const renderStopped = (supports: boolean) => renderToStaticMarkup(createElement(Main, {
    desktop: stopped, startup: { theme: 'light', version: 'test', supports_file_resume: supports } as StartupInfo,
  }));
  const unsupported = renderStopped(false);
  check(renderStopped(true).includes('继续转写') && !unsupported.includes('继续转写') && unsupported.includes('当前版本不支持从上次进度恢复'),
    '未按后台能力显示断点续写入口');
  file = applyEvent(file, event(3, 'capture.warning', '音频不连续'));
  file = applyEvent(file, event(4, 'capture.warning', '音频不连续'));
  file = applyEvent(file, event(5, 'capture.warning', '缓存不可写'));
  file = applyEvent(file, event(6, 'capture.warning', '其他会话', 'retired'));
  check(file.captureWarnings?.join('|') === '音频不连续|缓存不可写', '采集警告重复、遗漏或串会');
  file = applyEvent(file, event(7, 'capture.warning', '麦克风音频不连续或时间戳异常共 1 次'));
  file = applyEvent(file, event(8, 'capture.warning', '系统声音音频不连续或时间戳异常共 1 次'));
  file = applyEvent(file, event(9, 'capture.warning', '麦克风音频不连续或时间戳异常共 3 次'));
  check(file.captureWarnings?.join('|') === '音频不连续|缓存不可写|系统声音音频不连续或时间戳异常共 1 次|麦克风音频不连续或时间戳异常共 3 次', '累计次数应按采集通道各保留最新一条');
  check(!applyEvent(file, event(10, 'captions.reset', null, 's2')).captureWarnings?.length, '新会话保留了旧警告');
  check(!loadMeeting(file, meeting('other')).captureWarnings?.length, '打开历史会议保留了上一场采集警告');
  results.push('文件停止位置、采集警告去重和会话隔离');

  let receive: (value: BackendEventEnvelope) => void = () => {};
  const order: string[] = [];
  let currentHello = hello(), sourceReply: ReturnType<typeof deferred<AudioSourceState>> | undefined;
  let chatReply: ReturnType<typeof deferred<ChatConversation>> | undefined, snapshotReply: ReturnType<typeof deferred<Snapshot>> | undefined;
  let seq = 2;
  const stages: string[] = [];
  const deviceReplies: ReturnType<typeof deferred<DeviceInfo[]>>[] = [];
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
      if (method === 'devices.list') {
        const reply = deviceReplies.shift();
        if (!reply) throw new Error('首屏初始化不应枚举设备');
        return await reply.promise as BackendResult<M>;
      }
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
    async startup_stage({ name }) { stages.push(name); return null; },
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
  check(stages.join(',') === 'first_caption', '首条字幕跨重连重复计时');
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
  const mic: DeviceInfo = { id: 'sample-mic', kind: 'microphone', name: '测试麦克风' };
  const speaker: DeviceInfo = { id: 'sample-speaker', kind: 'system', name: '测试系统音源' };
  const oldDevices = deferred<DeviceInfo[]>(), newDevices = deferred<DeviceInfo[]>();
  deviceReplies.push(oldDevices, newDevices);
  const oldRefresh = state.refreshDevices(), newRefresh = state.refreshDevices();
  newDevices.resolve([mic]); await newRefresh;
  oldDevices.resolve([speaker]); await oldRefresh;
  check(state.value.devices[0] === mic && state.value.selectedDevices.microphone_id === mic.id && state.value.selectedDevices.system_id === null,
    '较早的设备应答覆盖了新列表，或系统 ID 未回退');
  const previousConnection = deferred<DeviceInfo[]>();
  deviceReplies.push(previousConnection);
  const previousRefresh = state.refreshDevices();
  const note = event(++seq, 'notes.changed', { action: 'from_chat' });
  receive(note); receive(note);
  receive(event(++seq, 'chat.preview', { meeting_id: 'm2', request_id: 'q', text: '回答', revision: 1 }));
  receive(event(++seq, 'models.download', { state: 'downloading', message: '', current: 1, total: 2 }));
  receive({ type: 'disconnected', seq: ++seq, message: '已断开' });
  receive({ type: 'connected', seq: ++seq, hello: currentHello });
  previousConnection.resolve([speaker]); await previousRefresh;
  check(state.value.devices[0] === mic, '重连后应用了旧连接设备列表');
  const emptyDevices = deferred<DeviceInfo[]>();
  deviceReplies.push(emptyDevices);
  const emptyRefresh = state.refreshDevices(); emptyDevices.resolve([]); await emptyRefresh;
  check(!state.value.devices.length && state.value.selectedDevices.microphone_id === null && state.value.selectedDevices.system_id === null,
    '空列表未同时投影两个默认设备 ID');
  results.push('设备刷新不参与主窗口锁，并按请求和连接版本丢弃旧结果');
  stop.forEach(unsubscribe => unsubscribe());
  receive(event(++seq, 'notes.changed', { action: 'from_chat' }));
  check(names.join(',') === 'summary.busy,summary.error,summary.export,summary.summary,summary.error,notes.changed,chat.preview,models.download,disconnected,connected',
    '事件名称、去重、连接事件或取消订阅行为不一致');
  results.push('原名事件广播、连接事件、总结状态和录音路径归属');

  state.dispose(); check(order.includes('unlisten'), '监听未释放');
  results.push('异步聊天与总结快照的会议切换保护');

  const hot = new DesktopState('light', {
    ...client,
    async backend_subscribe() { return { hello: hello(), connected: true, events: [] }; },
    async backend_connect() {
      const refreshed = hello();
      refreshed.snapshot.sequence = 50;
      receive({ type: 'connected', seq: 80, hello: refreshed });
      receive({ ...event(51, 'transcript', sentence), seq: 81 });
      receive({ ...event(52, 'finished', null), seq: 82 });
      return refreshed;
    },
  });
  await hot.start();
  await hot.connect(true);
  check(hot.value.backendSequence === 52 && hot.value.sequence === 82 && hot.value.finishedSession === 's1'
    && hot.value.meeting?.entries.length === 1, '热重连应答覆盖了较新的转写或结束事件');
  hot.dispose();
  results.push('热重连保留快照之后的转写与结束事件');

  let failList = true, listReads = 0;
  const listItem = { ...meeting('m1').metadata, directory: 'm1', title: '改名后' };
  const historyState = new DesktopState('light', {
    ...client,
    async backend_subscribe() { return { hello: hello(), connected: true, events: [] }; },
    async backend_call<M extends BackendMethod>(method: M, ..._args: {} extends BackendParams<M> ? [BackendParams<M>?] : [BackendParams<M>]) {
      if (method === 'meetings.list') {
        listReads++;
        if (failList) throw new Error('目录读取失败');
        return [listItem] as BackendResult<M>;
      }
      return { meeting_id: 'm1', messages: [] } as BackendResult<M>;
    },
  });
  await historyState.start();
  check(!historyState.value.meetingsReady && historyState.value.meetingsError, '目录失败被当作空列表');
  failList = false;
  await historyState.refreshMeetings();
  failList = true;
  await historyState.refreshMeetings();
  check(historyState.value.meetings[0] === listItem && historyState.value.meetingsError, '刷新失败清空了已有历史');
  receive(event(1, 'summary.export', '写入失败'));
  failList = false;
  receive(event(2, 'summary.export', ''));
  await Promise.resolve();
  check(listReads === 4 && historyState.value.meetingsReady && !historyState.value.meetingsError &&
    historyState.value.meeting?.metadata.id === 'm1' && !historyState.value.meeting.export_error, '修复后未刷新历史或切换了当前会议');
  historyState.dispose();
  results.push('目录失败保留列表，导出恢复后刷新并保留当前选择');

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
  desktop.patch({ connected: true, speakersAvailable: true, playbackAvailable: true, meeting: { ...meeting('m2'), recording_path: 'm2/recording.wav', export_error: '写入失败' } });
  const renderMain = (initialView: MainView) => renderToStaticMarkup(createElement(Main, { initialView, startup, desktop }));
  const workspace = renderMain('meeting');
  check(workspace.includes('录音播放进度') && workspace.includes('播放录音'), '已保存录音的会议缺少播放条');
  desktop.patch({ active: true });
  check(!renderMain('meeting').includes('录音播放进度'), '转写期间不应读取录音');
  desktop.patch({ active: false, playbackAvailable: false });
  check(!renderMain('meeting').includes('录音播放进度'), '服务不支持播放时不应提供播放条');
  desktop.patch({ playbackAvailable: true });
  check(workspace.includes('参会人') && workspace.includes('aria-label="发言人"') && workspace.includes('导出会议内容'), '会议页应分别显示参会人设置和发言人识别入口');
  for (const label of ['自动总结 · 每 5 分钟', '复制会议全部内容', '打开记录目录', '在文件夹中显示录音', '复制全部转写', '搜索和筛选转写', '后退 5 秒', '快进 5 秒', '播放倍速', '立即总结', '复制全部总结', '重试导出', '新建笔记', '整理笔记分组', '导入录音']) {
    check(workspace.includes(label), '会议页缺少插槽：' + label);
  }
  const chatView = renderMain('chat');
  check(chatView.includes('aria-label="会议问答"') && chatView.includes('返回会议记录') && !chatView.includes('transcript-card'), '问答未替换主工作区');
  const settingsView = renderMain('settings');
  check(settingsView.includes('外观与窗口') && settingsView.includes('AI 连接') && renderMain('profiles').includes('返回 AI 连接'), '设置或配置子视图未挂载');
  desktop.setSummaryState('暂无新增发言');
  check(renderMain('meeting').includes('<span>暂无新增发言</span>'), '无新内容的总结状态未显示在底栏');
  check(workspace.includes('每 5 分钟自动总结新发言。也可选择「立即总结」。'), '自动总结开启时空状态提示错误');
  desktop.patch({ configuration: { ...desktop.value.configuration, interval_minutes: 10 } });
  check(renderMain('meeting').includes('每 10 分钟自动总结新发言'), '总结间隔变更后空状态提示未更新');
  desktop.patch({ configuration: { ...desktop.value.configuration, automatic_summary: false } });
  check(renderMain('meeting').includes('自动总结已关闭。转写开始后可选择「立即总结」。'), '自动总结关闭时空状态提示错误');
  results.push('立即总结无新内容的底栏状态和自动总结空状态');
  const caption = renderToStaticMarkup(createElement(Caption, { startup }));
  check(caption.includes('aria-label="翻译设置"') && caption.indexOf('翻译设置') < caption.indexOf('展开历史'), '字幕底栏翻译插槽位置不一致');
  check(!captionWindowExpanded(false, false) && captionWindowExpanded(false, true) && captionWindowExpanded(true, true) && captionWindowExpanded(true, false), '翻译设置开关或历史展开的窗口高度错误');
  results.push('字幕翻译设置开关与历史展开的窗口高度投影');
  const modal = renderToStaticMarkup(createElement(Modal, {
    title: '模型管理', description: '模型说明', footer: createElement('button', null, '关闭'), onClose: () => {},
  }, '模型列表'));
  check(/<h2 class="ui-modal-title"[^>]*>模型管理<\/h2><div class="ui-modal-body"><p[^>]*>模型说明<\/p>模型列表<\/div><footer class="ui-modal-footer"><button>关闭<\/button><\/footer>/.test(modal),
    '弹窗标题及关闭操作必须位于滚动正文之外');
  const modalStyle = styles.match(/\.ui-modal\s*\{([^}]*)\}/)?.[1] ?? '';
  const bodyStyle = styles.match(/\.ui-modal-body\s*\{([^}]*)\}/)?.[1] ?? '';
  check(['max-height: calc(100dvh - 24px)', 'display: flex', 'flex-direction: column', 'overflow: clip'].every(rule => modalStyle.includes(rule)) &&
    /\.ui-modal-title,\s*\.ui-modal-footer\s*\{\s*flex:\s*none;/.test(styles) &&
    ['min-height: 0', 'overflow: auto'].every(rule => bodyStyle.includes(rule)), '弹窗应限制在视口内，仅正文可收缩和滚动');
  results.push('共享弹窗限制视口高度，仅正文滚动，标题和底部操作固定');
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

  const draft = createViewState('chat');
  draft.setQuestion('尚未发送'); draft.back(); draft.show('chat'); draft.toggleSettings(); draft.show('chat');
  check(draft.question() === '尚未发送', '离开问答视图丢失了窗口草稿');
  draft.setQuestion('后来编辑');
  draft.setQuestion(text => text === '尚未发送' ? '' : text);
  check(draft.question() === '后来编辑', '早先发送完成清空了当前草稿');
  results.push('问答草稿跨视图和会议保留，迟到发送不清除后续编辑');

  let preparing = applyEvent(initial, event(1, 'state', { mode: 'file', state: 'preparing', active: true }));
  preparing = applyEvent(preparing, event(2, 'progress', { stage: 'native_weights', seconds: 0, state: 'started' }), 500);
  check(describeView('settings', preparing.preparation, 2800).windowTitle === '言川 · 将模型装入设备 · 进行中… · 2s', '标题栏读秒未使用最新准备阶段');
  preparing = applyEvent(preparing, event(3, 'progress', { stage: 'warmup', seconds: 0, state: 'started' }), 3000);
  check(describeView('meeting', preparing.preparation, 3000).detail.endsWith(' · 0s'), '阶段切换未重新计时');
  preparing = applyEvent(preparing, event(4, 'state', { mode: 'file', state: 'recording', active: true }));
  check(describeView('meeting', preparing.preparation, 3100).detail === '会议转写', '离开准备状态未恢复窗口标题');
  const startupStages: string[] = [];
  const captionState = new DesktopState('light', { ...client,
    async backend_subscribe() { return { hello: hello(), connected: true, events: [] }; },
    async startup_stage({ name }) { startupStages.push(name); return null; },
  });
  await captionState.start();
  receive(event(1, 'captions', { confirmed: [], pending: { key: 'empty', text: '  ', start_seconds: 0 } }));
  receive(event(2, 'captions', { confirmed: [{ key: 'stale', text: sentence.text, start_seconds: 0 }], pending: null }, 'old'));
  check(!startupStages.length, '空白或过期字幕触发了启动埋点');
  receive(event(3, 'captions', { confirmed: [], pending: { key: 'valid', text: sentence.text, start_seconds: 0 } }));
  receive(event(4, 'transcript', sentence)); captionState.dispose();
  check(startupStages.join(',') === 'first_caption', '待定字幕未触发首条字幕埋点或重复计时');
  results.push('标题栏准备读秒和首条非空字幕启动计时');

  const exception = new TypeError('fixture-message\n    at http://tauri.localhost/assets/forged.js:1:1');
  exception.stack = exception.toString() + '\n    at foo (http://tauri.localhost/assets/index-abc.js:12:3)\n    at https://example.com/assets/other.js:1:2\n    at http://tauri.localhost/src/App.tsx?payload=fixture:4:5';
  const diagnostic = diagnosticFields(exception, 'http://tauri.localhost');
  check(diagnostic.kind === 'TypeError' && diagnostic.stack === '/assets/index-abc.js:12:3' &&
    !diagnosticFields('fixture-payload', 'http://tauri.localhost').stack, '前端异常投影包含消息、载荷、外部网址或查询串');
  results.push('异常与未处理拒绝的诊断字段只含类型及本地代码位置');

  results.push(...await checkBrowserMock());
  results.push(await checkMeetingProfile());

  for (const module of Object.values(featureChecks)) results.push(...await module.runChecks());
  return results;
}

async function checkMeetingProfile() {
  const channel = new BroadcastChannel('t5b-check-' + crypto.randomUUID());
  const mock = createBrowserMock(new URLSearchParams('empty&profile'), channel);
  const profile = mock.profile!;
  const call: DesktopClient['backend_call'] = (method, ...params) =>
    mock.invoke('backend_call', { method, params: params[0] ?? {} });
  const state = new DesktopState('light', {
    listen: mock.listen,
    backend_call: call,
    backend_subscribe: () => mock.invoke<BackendSubscription>('backend_subscribe', {}),
    backend_connect: () => mock.invoke<Hello>('backend_connect', {}),
  });
  try {
    await state.start();
    await call('session.start', { mode: 'meeting', title: '', file: null, selection: { source: 'both', language: 'auto' } });
    check(!!state.value.preparation, '模拟会话未进入准备读秒');
    profile.beginRecording();
    check(state.value.active && !state.value.preparation, '录制开始后仍残留准备读秒');
    const captionsBefore = state.value.captions;
    profile.pushCaption(1);
    check(state.value.captions === captionsBefore, '待定字幕更新复制了整段确认字幕历史');
    profile.pushCaption(4);
    check(state.value.captions.length === 1 && state.value.meeting?.entries.length === 1, '确认字幕或语义原文未投影');
    await call('session.stop', { session_id: state.value.session_id });
    check(!state.value.active && !state.value.preparation && state.value.finishedSession === state.value.session_id &&
      state.value.state === 'ended' && !state.value.pending, '会议结束后仍残留录制、准备或待定字幕状态');
    const { backend } = profile.counts();
    check(backend['session.start'] === 1 && backend['session.stop'] === 1 && !backend.snapshot &&
      !backend['devices.list'] && !backend['chat.usage'] && !backend['subtitle.split'], '主会议视图的字幕流触发了额外后台请求');
    return '性能夹具覆盖准备、录制、结束及主窗口流式事件请求边界';
  } finally { state.dispose(); channel.close(); }
}

async function checkBrowserMock() {
  const channel = 't3-check-' + crypto.randomUUID();
  const mainChannel = new BroadcastChannel(channel), captionChannel = new BroadcastChannel(channel);
  try {
    const main = createBrowserMock(new URLSearchParams('export-error'), mainChannel);
    const caption = createBrowserMock(new URLSearchParams('captions'), captionChannel);
    const call = <T>(method: BackendMethod, params = {}) => main.invoke<T>('backend_call', { method, params });
    const projectedCaption = deferred<CaptionState | null>();
    const opened = deferred<boolean>(), closed = deferred<boolean>();
    check(!(await main.invoke<{ visible: boolean }>('captions_visibility', {})).visible, '字幕窗初始状态应为隐藏');
    await main.listen<{ visible: boolean }>('caption-visibility', value => {
      if (value.visible) opened.resolve(true);
      else closed.resolve(true);
    });
    const visibilityTimer = setTimeout(() => { opened.resolve(false); closed.resolve(false); }, 1500);
    try {
      await caption.invoke('captions_state', {});
      check(await opened.promise, '首次显示未请求主窗同步');
      captionChannel.postMessage({ name: 'caption-state.closed' });
      check(await closed.promise, '关闭后未停止主窗同步');
    } finally { clearTimeout(visibilityTimer); }
    const captionSettings = { enabled: false, display_mode: 'original', target_language: 'ja', api_profile_id: null };
    const configEvents: Configuration[] = [];
    await caption.listen<CaptionState>('caption-state', value => {
      if (value.configuration.captions.target_language === 'ja') projectedCaption.resolve(value);
    });
    await main.listen<BackendEventEnvelope>('backend-event', event => {
      if (event.type !== 'event' || event.name !== 'configuration') return;
      const configuration = event.data.payload;
      configEvents.push(configuration);
      void main.invoke('captions_state', { value: { configuration: { appearance: configuration.appearance, captions: configuration.captions } } });
    });
    await call('window.configure', { close_to_tray: true });
    await call('schedule.set', { minutes: 15, automatic: true });
    await call('chat.configure', { context_tokens: 8192 });
    await caption.invoke('backend_call', { method: 'captions.configure', params: captionSettings });
    const timer = setTimeout(() => projectedCaption.resolve(null), 1000);
    const returned = await projectedCaption.promise; clearTimeout(timer);
    const configuration = await call<Configuration>('configuration.get');
    const reconnected = (await main.invoke<Hello>('backend_connect', {})).configuration;
    check(configEvents.length === 4 && returned?.configuration.captions.enabled === false && !('api_profiles' in returned.configuration) &&
      configuration.close_to_tray && configuration.interval_minutes === 15 && configuration.chat_context_tokens === 8192 &&
      reconnected.captions.target_language === 'ja', '跨窗字幕设置未经主模拟处理，或重连丢失共享配置');

    const [latest, earlier] = await call<MeetingItem[]>('meetings.list');
    await call('meetings.open', { directory: earlier.directory });
    check(await call('summary.request') && (await call<Snapshot>('snapshot')).summary_busy, '模拟总结忙碌未先写入快照');
    await call('meetings.open', { directory: latest.directory });
    const extracted = await call<{ source_request_id: string }>('notes.from_chat', { meeting_id: 'preview-1', request_id: 'preview-q' });
    check(extracted.source_request_id === 'preview-q', '跨会议摘录未读到来源回答');
    await call('meetings.open', { directory: earlier.directory });
    check((await call<Snapshot>('snapshot')).summary_busy, '重新打开运行中的原会议未恢复总结状态');
    await call('meetings.open', { directory: latest.directory });
    await new Promise(resolve => setTimeout(resolve, 700));
    check((await call<Snapshot>('snapshot')).meeting?.metadata.id === 'preview-1' && !(await call<Snapshot>('snapshot')).meeting?.export_error,
      '后台完成的总结污染了当前会议');
    await call('meetings.open', { directory: earlier.directory });
    const saved = await call<Snapshot>('snapshot');
    check(!saved.summary_busy && saved.summary_state === '总结已保存' && saved.meeting?.summaries.length === 1 &&
      saved.meeting.metadata.summary_cursor === 1 && !!saved.meeting.export_error, '重新打开原会议未恢复总结、检查点和导出错误');
    await call('meetings.export');
    check(!(await call<Snapshot>('snapshot')).meeting?.export_error && !await call('summary.request'), '导出重试未清除警告或成功总结被重复提交');
    return ['浏览器模拟跨窗字幕配置、共享配置重连、跨会议摘录与总结导出持久化'];
  } finally { mainChannel.close(); captionChannel.close(); }
}
