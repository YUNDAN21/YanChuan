import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createMockRegistry, type EmitMockEvent, type RegisterMock } from '../../dev/mock';
import { applyEvent, initial, loadMeeting } from '../../model';
import type { BackendMethod, BackendParams, BackendResult } from '../../protocol/client';
import type { BackendEventEnvelope } from '../../protocol/events';
import type { ChatMessage, MeetingData } from '../../protocol/types';
import { createEventBus } from '../../state/events';
import {
  copyHistoryMeeting, copyMeetingContent, exportMeetingContent, ExportWarning, HistoryMeetingActions,
  meetingExportTitle, MeetingToolbarActions, requestSummary, SummaryActions, TranscriptActions,
} from './MeetingSlots';
import { registerMocks } from './mock';
import { copyNoteContent, exportNoteMarkdown, loadNotesTree, Notebook } from './notebook';

function check(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function rejected(action: () => Promise<unknown>, expected: string) {
  try { await action(); }
  catch (error) {
    check(error instanceof Error && error.message === expected, '收到不同的错误：' + String(error));
    return;
  }
  throw new Error('应返回错误：' + expected);
}

const makeMeeting = (id: string): MeetingData => ({
  directory: 'preview/' + id,
  metadata: { id, title: '会议 ' + id, started_at: '2026-12-10T00:00:00Z', ended_at: null, status: 'ended', summary_cursor: 0 },
  entries: [{ id: 1, source_key: id, text: '独立转写 ' + id, start_seconds: 0, end_seconds: 2 }],
  summaries: [],
});

function buttonDisabled(html: string, label: string) {
  const button = html.match(/<button\b[^>]*>[\s\S]*?<\/button>/g)?.find(button => button.includes(label));
  check(button, '缺少按钮：' + label);
  return / disabled=""/.test(button);
}

async function checkMeetingActions(meeting: MeetingData) {
  const tools = renderToStaticMarkup(createElement(MeetingToolbarActions, { meeting, connected: false, busy: true }));
  check(!buttonDisabled(tools, '打开记录目录'), '离线工具栏禁用了打开记录目录');
  check(buttonDisabled(tools, '复制会议全部内容'), '离线工具栏仍能复制');
  check(buttonDisabled(tools, '导出会议内容'), '离线工具栏仍能导出');
  check(!tools.includes('在文件夹中显示录音'), '无录音路径时仍显示录音按钮');
  const onlineTools = renderToStaticMarkup(createElement(MeetingToolbarActions, { meeting, connected: true, busy: false }));
  check(!buttonDisabled(onlineTools, '导出会议内容'), '有内容且在线时禁用了导出菜单');
  const recorded = { ...meeting, recording_path: meeting.directory + '/recording.wav' };
  check(!buttonDisabled(renderToStaticMarkup(createElement(MeetingToolbarActions,
    { meeting: recorded, connected: false, busy: false })), '在文件夹中显示录音'), '离线时未保留显示录音');

  const item = { ...meeting.metadata, directory: meeting.directory };
  for (const [connected, current, locked, expected] of [
    [true, true, true, true], [true, false, true, false], [true, false, false, true], [false, true, false, false],
  ]) {
    const menu = renderToStaticMarkup(createElement(HistoryMeetingActions,
      { item, current, connected, locked, closeMenu: () => {}, openMeeting: async () => true }));
    check(!buttonDisabled(menu, '打开记录目录'), '历史目录操作依赖连接或录音状态');
    check(buttonDisabled(menu, '复制全部内容') === !expected, '历史复制的可用条件错误');
  }

  const operations: string[] = [];
  const copy = async () => { operations.push('copy'); };
  const opening = async () => { operations.push('open'); return false; };
  await copyHistoryMeeting(true, opening, copy);
  await copyHistoryMeeting(false, opening, copy);
  let finishOpening!: (opened: boolean) => void;
  const pending = copyHistoryMeeting(false, () => new Promise(resolve => { finishOpening = resolve; }), copy);
  check(operations.join(',') === 'copy,open', '历史复制未等待打开，或被抢占后仍复制');
  finishOpening(true);
  await pending;
  check(operations.join() === ['copy', 'open', 'copy'].join(), '成功打开历史后未复制');
  await rejected(() => copyHistoryMeeting(false, async () => { throw new Error('打开失败'); }, copy), '打开失败');
  check(operations.length === 3, '打开异常后复制了当前会议');

  const notices: string[] = [];
  const clipboard: string[] = [];
  const io = {
    content: async (kind: string) => ({ text: '原文 ' + kind + '\n' }),
    write: async ({ text }: { text: string }) => { clipboard.push(text); return null; },
    notify: (text: string) => { notices.push(text); },
  };
  for (const kind of ['all', 'transcript', 'summaries'] as const) await copyMeetingContent(kind, 'fixture', io);
  check(notices.join(',') === '已复制会议全部内容,已复制全部转写,已复制全部总结', '复制通知不同于 WinUI');
  check(clipboard.join('') === '原文 all\n原文 transcript\n原文 summaries\n', '更改了后台返回的原文');
  await copyMeetingContent('all', 'fixture', { ...io, content: async () => ({ text: ' \n' }) });
  await rejected(() => copyMeetingContent('all', 'fixture', { ...io, write: async () => { throw new Error('剪贴板写入失败'); } }), '剪贴板写入失败');
  check(notices.length === 3 && clipboard.length === 3, '空内容或写入异常仍提示复制成功');

  const exportNotices: string[] = [];
  const savedFiles: { title: string; text: string; format: 'md' | 'txt' }[] = [];
  const exportIo = {
    content: async (kind: string) => ({ text: '# 会议\n' + kind }),
    save: async (options: { title: string; text: string; format: 'md' | 'txt' }) => { savedFiles.push(options); return true; },
    notify: (text: string) => { exportNotices.push(text); },
  };
  check(meetingExportTitle('季度复盘', 'all') === '季度复盘'
    && meetingExportTitle('季度复盘', 'transcript') === '季度复盘-转写'
    && meetingExportTitle('', 'summaries') === '会议记录-总结', '会议导出文件名后缀不一致');
  for (const kind of ['all', 'transcript', 'summaries'] as const) {
    check(await exportMeetingContent(kind, 'fixture', '季度复盘', exportIo) === true, '会议导出未返回成功');
  }
  check(exportNotices.join(',') === '已导出会议全部内容,已导出全部转写,已导出全部总结', '会议导出提示不一致');
  check(savedFiles.every(file => file.format === 'md') && savedFiles[1].title === '季度复盘-转写', '会议导出参数错误');
  check(await exportMeetingContent('all', 'fixture', '季度复盘', { ...exportIo, save: async () => false }) === false, '取消导出应返回 false');
  check(await exportMeetingContent('all', 'fixture', '季度复盘', { ...exportIo, content: async () => ({ text: '  ' }) }) === false, '空内容不应触发导出');
  check(exportNotices.length === 3, '取消或空内容错误提示导出成功');

  const noteCopied: string[] = [];
  const noteNotices: string[] = [];
  check(await copyNoteContent('**重点**\n- 项 1', {
    write: async ({ text }) => { noteCopied.push(text); return null; },
    notify: text => { noteNotices.push(text); },
  }) === true, '复制笔记正文未返回成功');
  check(noteCopied[0] === '**重点**\n- 项 1' && noteNotices[0] === '已复制笔记正文', '复制笔记正文改变了格式或提示错误');
  check(await copyNoteContent('   ', {
    write: async ({ text }) => { noteCopied.push(text); return null; },
    notify: text => { noteNotices.push(text); },
  }) === false && noteCopied.length === 1, '空白笔记正文触发了复制');
  const noteExports: { title: string; text: string; format: 'md' | 'txt' }[] = [];
  check(await exportNoteMarkdown({ title: '周会纪要', content: '- 结论 1\n- 结论 2' }, {
    save: async options => { noteExports.push(options); return true; },
    notify: text => { noteNotices.push(text); },
  }) === true, '导出笔记 Markdown 未返回成功');
  check(noteExports[0].title === '周会纪要' && noteExports[0].format === 'md'
    && noteExports[0].text === '# 周会纪要\n\n- 结论 1\n- 结论 2', '导出笔记 Markdown 内容或标题错误');
  check(await exportNoteMarkdown({ title: '已有标题', content: '# 自定义标题\n\n正文' }, {
    save: async options => { noteExports.push(options); return true; },
    notify: text => { noteNotices.push(text); },
  }) === true && noteExports[1].text === '# 自定义标题\n\n正文', '已有 Markdown 一级标题时重复添加了标题');
  check(await exportNoteMarkdown({ title: '取消测试', content: '内容' }, {
    save: async () => false,
    notify: text => { noteNotices.push(text); },
  }) === false && noteNotices.length === 3, '取消笔记导出错误提示成功');

  const transcriptCard = renderToStaticMarkup(createElement(TranscriptActions, { meeting, connected: true, busy: false }));
  check(!buttonDisabled(transcriptCard, '复制全部转写'), '有已确认转写时禁用了复制');
  const summaryCard = renderToStaticMarkup(createElement(SummaryActions,
    { meeting, connected: true, busy: false, summaryBusy: true, onSummaryState: () => {} }));
  check(buttonDisabled(summaryCard, '立即总结') && summaryCard.includes('总结中…'), '总结忙碌状态没有禁用请求');
  check(buttonDisabled(summaryCard, '复制全部总结'), '没有总结时仍允许复制');
  const states: string[] = [];
  await requestSummary(text => states.push(text), async () => false);
  await requestSummary(text => states.push(text), async () => true);
  await rejected(() => requestSummary(text => states.push(text), async () => { throw new Error('总结失败'); }), '总结失败');
  check(states.join(',') === '暂无新增发言', '总结返回状态没有正确交给主窗口');
}

export async function runChecks() {
  let meeting: MeetingData | null = makeMeeting('A');
  await checkMeetingActions(meeting);
  const registered = createMockRegistry();
  for (const method of ['schedule.set', 'meetings.content', 'meetings.export', 'summary.request', 'notes.groups',
    'notes.list', 'notes.group.create', 'notes.group.rename', 'notes.group.delete', 'notes.meeting_group',
    'notes.create', 'notes.update', 'notes.delete', 'notes.from_chat'] as const) {
    check(registered.has(method), '功能 mock 未注册：' + method);
  }

  let model = loadMeeting(initial, meeting);
  const bus = createEventBus();
  const actions: string[] = [];
  let lastNotesTree: ReturnType<typeof loadNotesTree> | undefined;
  const emit: EmitMockEvent = (name, payload) => {
    const seq = model.sequence + 1;
    const event = { type: 'event', seq, name, data: { type: 'event', name, seq, payload, session_id: null } } as BackendEventEnvelope;
    model = applyEvent(model, event);
    bus.publish(event);
  };
  const handlers = new Map<BackendMethod, (params: never, emit: EmitMockEvent) => unknown>();
  const register: RegisterMock = (method, handler) => { handlers.set(method, handler); };
  const message = (role: string, text: string, status = 'completed'): ChatMessage => ({
    id: role === 'user' ? 1 : 2, role, text, status, request_id: 'q', error: '', model: '', created_at: '', through_entry: 0,
  });
  const source = {
    meeting: async () => meeting,
    configuration: async () => model.configuration,
    chat: async (id: string) => [message('user', '会议 ' + id + ' 的问题'), message('assistant', '**会议 ' + id + ' 的回答**')],
    summaryDelay: 0,
    summaryError: '',
    exportError: '无法写入导出文件',
  };
  registerMocks(register, source);
  const call = async <M extends BackendMethod>(
    method: M, ...[params]: {} extends BackendParams<M> ? [params?: BackendParams<M>] : [params: BackendParams<M>]
  ): Promise<BackendResult<M>> => {
    const handler = handlers.get(method);
    check(handler, '未注册 mock：' + method);
    return await handler((params ?? {}) as never, emit) as BackendResult<M>;
  };

  await call('schedule.set', { minutes: 12, automatic: false });
  check(model.configuration.interval_minutes === 12 && !model.configuration.automatic_summary, '禁用和间隔没有经配置事件更新');
  await call('schedule.set', { minutes: 1, automatic: true });
  check(model.configuration.automatic_summary, '未重新启用自动总结');
  await rejected(() => call('schedule.set', { minutes: 121, automatic: true }), '自动总结间隔须为 1–120 分钟');
  check(await call('summary.request') && model.summary_busy, '模拟总结未进入忙碌');
  await new Promise(resolve => setTimeout(resolve, 0));
  check(!model.summary_busy && !!model.meeting?.export_error, '导出警告没有随总结事件呈现');
  const warning = () => renderToStaticMarkup(createElement(ExportWarning,
    { error: model.meeting?.export_error ?? '', connected: true, busy: false }));
  check(warning().includes('无法写入导出文件') && !buttonDisabled(warning(), '重试导出'), '导出失败未展示警告和重试');
  check((await call('meetings.export')).success && warning() === '', '重试成功后警告未消失');
  check(!await call('summary.request'), '已成功总结的转写再次产生总结');
  check((await call('meetings.content', { meeting_id: model.meeting!.metadata.id, kind: 'summaries' })).text.includes('独立转写 A'), '模拟总结未保存到对应会议');

  const stopNotes = bus.subscribe('notes.changed', ({ action }) => {
    actions.push(action);
    lastNotesTree = loadNotesTree(call);
  });
  const notebook = new Notebook(call);
  await notebook.load({ meetingId: 'A', createNote: true });
  check(notebook.group?.meeting_id === 'A' && notebook.note, '新建笔记未进入会议分组');
  const first = notebook.note;
  await notebook.save({ title: '手动笔记', content: '# 首稿' });
  await notebook.createNote();
  check(notebook.note, '没有选中新建笔记');
  const second = notebook.note;
  const invalid = { title: ' ', content: '未保存草稿' };
  await rejected(() => notebook.selectNote(first.id, invalid), '名称须为非空单行文字');
  check(notebook.note?.id === second.id, '自动保存失败仍切换了笔记');
  await notebook.selectNote(first.id, { title: '第二条笔记', content: '切换前保存' });
  check(notebook.note?.content === '# 首稿', '选中笔记未恢复已保存 Markdown');
  const meetingGroupId = notebook.group.id;
  await notebook.createGroup();
  check(notebook.group, '未选中新建分组');
  const customId = notebook.group.id;
  await notebook.renameGroup('自定义分组');
  let pendingRename = true;
  const retryRename = new Notebook((async (method: string, params: unknown) => {
    const result = await (call as (key: string, params: unknown) => Promise<unknown>)(method, params);
    if (method === 'notes.group.rename' && pendingRename) {
      pendingRename = false;
      throw new Error('模拟应答超时');
    }
    return result;
  }) as typeof call);
  await retryRename.load({ meetingId: null, groupId: customId });
  await rejected(() => retryRename.renameGroup('临时名称'), '模拟应答超时');
  await retryRename.renameGroup('自定义分组');
  check((await call('notes.groups')).find(g => g.id === customId)?.title === '自定义分组', '超时后没有确认分组名称');
  await notebook.createNote();
  await rejected(() => notebook.switchGroup(meetingGroupId, invalid), '名称须为非空单行文字');
  check(notebook.group?.id === customId, '自动保存失败仍切换了分组');
  await notebook.switchGroup(meetingGroupId, { title: '自定义笔记', content: '切换分组前保存' });
  check((await call('notes.list', { group_id: customId }))[0]?.content === '切换分组前保存', '切换分组前未保存正文');
  await notebook.deleteNote();
  check((await call('notes.list', { group_id: meetingGroupId })).length === 1, '未删除选中的笔记');
  await notebook.switchGroup(customId, notebook.note ?? { title: '', content: '' });
  await notebook.deleteGroup();
  await rejected(() => call('notes.list', { group_id: customId }), '笔记分组不存在');
  await rejected(() => call('notes.from_chat', { meeting_id: 'A', request_id: 'missing' }), '该回答尚未完成或不存在');
  const excerpt = await call('notes.from_chat', { meeting_id: 'A', request_id: 'q' });
  check(excerpt.content === '**会议 A 的回答**', '摘录正文不是来源会议的原始 Markdown');
  await call('notes.update', { note_id: excerpt.id, title: '编辑后的摘录', content: '手动编辑' });
  meeting = makeMeeting('B');
  const other = await call('notes.from_chat', { meeting_id: 'B', request_id: 'q' });
  const repeated = await call('notes.from_chat', { meeting_id: 'A', request_id: 'q' });
  check(other.group_id !== excerpt.group_id && other.content === '**会议 B 的回答**', '相同请求 ID 跨会议串组');
  check(repeated.id === excerpt.id && repeated.content === '手动编辑' && repeated.title === '编辑后的摘录', '重复摘录覆盖了笔记编辑');
  meeting = null;
  emit('meeting.deleted', { id: 'A', directory: 'preview/A', title: '会议 A', current: true });
  const tree = await loadNotesTree(call);
  check(tree.some(({ notes }) => notes.some(note => note.id === excerpt.id)), '删除会议或清空当前会议后丢失笔记');
  check((await lastNotesTree)?.some(({ notes }) => notes.some(note => note.id === other.id)) &&
    actions.includes('from_chat') && actions.includes('group.delete'), 'notes.changed 未广播，或刷新缺少最新笔记');
  stopNotes();

  meeting = makeMeeting('C');
  model = loadMeeting(model, meeting);
  source.summaryError = '总结失败';
  check(await call('summary.request') && model.summary_busy, '模拟失败的总结没有开始');
  await new Promise(resolve => setTimeout(resolve, 0));
  check(!model.summary_busy && model.summary_state === '总结失败' && !model.meeting?.export_error, '总结失败没有正确清除忙碌或错误地显示导出警告');
  source.summaryError = '';
  check(await call('summary.request'), '总结失败推进了总结检查点');
  // The second request completed after the user opened another meeting.
  meeting = makeMeeting('D');
  emit('meeting.loaded', meeting);
  await new Promise(resolve => setTimeout(resolve, 0));
  check(model.meeting?.metadata.id === 'D' && !model.summary_busy && !model.meeting.export_error,
    '旧会议后台总结污染了新会议');

  return [
    '会议复制文案和错误、离线目录、录音入口、历史切换与抢占',
    '自动总结开关和间隔、立即总结忙碌和无新内容、导出失败及成功重试',
    '笔记和分组增删改、切换前保存、保存失败保留选择、笔记树事件刷新',
    '摘录按会议归属、重复摘录保留编辑、删除会议后保留笔记',
  ];
}
