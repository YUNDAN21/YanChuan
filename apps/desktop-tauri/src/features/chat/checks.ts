import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { EmitMockEvent, RegisterMock } from '../../dev/mock';
import { applyEvent, initial, loadChat, loadMeeting } from '../../model';
import type { BackendMethod, BackendParams, BackendResult, backend_call } from '../../protocol/client';
import type { BackendEventEnvelope } from '../../protocol/events';
import type { ApiProfile, ChatContextUsage, MeetingData, NoteEntry } from '../../protocol/types';
import { ChatView } from './ChatView';
import { addAnswerToNotes, answerState, capacityValue, chatQuickQuestions, contextNotice, copyAnswer, followsLatest, isSendShortcut,
  optionsLabel, retryQuestion, usageDelay, usageDescription, usageLevel, usagePercent, visiblePreview } from './chatLogic';
import { fetchProfileCatalog, profileError } from '../../protocol/profileCatalog';
import { createUsageRefresh } from './contextUsage';
import { registerMocks } from './mock';

function check(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function expectFailure(task: () => unknown, message: string) {
  try { await task(); }
  catch { return; }
  throw new Error(message);
}

const meeting = (id: string): MeetingData => ({ directory: id,
  metadata: { id, title: id, started_at: '', ended_at: null, status: 'ended', summary_cursor: 0 }, entries: [], summaries: [],
});

async function checkUsage() {
  const usage: ChatContextUsage = { meeting_id: 'A', estimated_tokens: 12000, reserved_tokens: 4096,
    total_tokens: 16100, context_tokens: 8192, over_budget: true, retrieval_mode: true, source_tokens: 52000, tool_tokens: 2048 };
  check(usagePercent(usage) === 100 && usageLevel(usage) === 'over' && usageDescription(usage).includes('16,100 / 8,192 token（100.0%）')
    && usageDescription(usage).includes('已超出上限，可压缩聊天历史或调整容量') && usageDescription(usage).includes('查阅原文预留 2,048'), '超限用量提示或查询预留不一致');
  const warningUsage: ChatContextUsage = { ...usage, total_tokens: 6600, context_tokens: 8192, over_budget: false };
  check(usageLevel(warningUsage) === 'warning' && usageDescription(warningUsage).includes('接近上下文上限'), '80% 用量预警级别或提示不一致');
  check(usageLevel({ ...warningUsage, total_tokens: 4000 }) === 'normal', '正常用量误判为预警');
  check(usagePercent({ ...usage, context_tokens: 0 }) === 0 && usageDescription({ ...usage, retrieval_mode: false, over_budget: false }).includes('完整原文约 52,000，本次提交全文'), '一次提交用量提示不一致');
  for (const invalid of ['', '8191', '8192.1', 'Infinity', '2147483648']) await expectFailure(() => capacityValue(invalid), '不合法的上下文容量被接受');
  check(capacityValue('8192') === 8192 && capacityValue('2147483647') === 2147483647, '上下文容量整数边界不一致');

  let readNext!: () => void;
  const calls: string[] = [];
  const replies: { resolve: (value: ChatContextUsage) => void; reject: () => void }[] = [];
  const displayed: ChatContextUsage[] = [];
  const failures: string[] = [];
  const nextCall = () => new Promise<void>(resolve => { readNext = resolve; });
  const refresh = createUsageRefresh('A', draft => {
    calls.push(draft);
    readNext();
    return new Promise((resolve, reject) => replies.push({ resolve, reject: () => reject(new Error('模拟用量获取失败')) }));
  }, value => displayed.push(value), () => failures.push('fetch'));

  try {
    let tick = nextCall();
    refresh.schedule('过时草稿'); refresh.schedule('新草稿');
    check(usageDelay === 350 && calls.length === 0, '上下文用量没有去抖');
    await tick;
    check(calls.join() === '新草稿', '用量查询没有使用最近草稿');
    tick = nextCall();
    refresh.schedule('新修订');
    replies[0].resolve(usage);
    await tick;
    check(displayed.length === 0 && calls.slice(-1)[0] === '新修订', '修订后的草稿展示了旧用量');
    tick = nextCall();
    replies[1].resolve({ ...usage, meeting_id: 'B' });
    await Promise.resolve();
    check(displayed.length === 0, '显示了其他会议的用量');
    refresh.schedule('最新草稿'); await tick;
    replies[2].resolve(usage); await Promise.resolve();
    check(displayed[0] === usage, '正确的用量未显示');
    tick = nextCall();
    refresh.schedule('模拟错误'); await tick;
    replies[3].reject(); await Promise.resolve();
    check(failures.join() === 'fetch', '当前用量错误未反馈');
    tick = nextCall();
    refresh.schedule('离开前输入'); await tick;
    refresh.dispose(); replies[4].resolve(usage); await Promise.resolve();
    check(displayed[1] === undefined, '离开后仍发布了用量');
  } finally { refresh.dispose(); }
}

export async function runChecks() {
  let id = 'A';
  let state = loadMeeting({ ...initial, connected: true }, meeting(id));
  const timers: (() => void)[] = [];
  const handlers = new Map<BackendMethod, (params: never, emit: EmitMockEvent) => unknown>();
  const register: RegisterMock = (method, handler) => {
    check(!handlers.has(method), '重复注册问答 mock');
    handlers.set(method, handler);
  };
  let seq = 0;
  const emit: EmitMockEvent = (name, payload) => {
    const next = ++seq;
    state = applyEvent(state, { seq: next, type: 'event', name, data: { type: 'event', seq: next, name, payload } } as BackendEventEnvelope);
  };
  const call = async <M extends BackendMethod>(method: M, params: BackendParams<M>): Promise<BackendResult<M>> => {
    const handler = handlers.get(method);
    check(handler, `缺少问答 mock ${method}`);
    return await handler(params as never, emit) as BackendResult<M>;
  };
  const configured = { ...initial.configuration, api_profiles: [
    { id: 'fixture', name: '测试连接', base_url: '', model: 'default', api_key: '', protocol: 'openai', connection: 'api', executable: '' },
  ] };
  registerMocks(register, { currentMeeting: async () => id, configuration: async () => configured, schedule: task => timers.push(task) });
  check(handlers.size === 7, '问答 mock 超出方法归属');
  const settle = () => timers.splice(0).forEach(task => task());
  async function open(next: string) {
    id = next;
    state = loadMeeting(state, meeting(id));
    state = loadChat(state, await call('chat.list', {}));
  }
  const markup = () => renderToStaticMarkup(createElement(ChatView, {
    meeting: state.meeting, connected: state.connected, configuration: state.configuration, messages: state.chat,
    context: state.chat_context, activity: state.chat_activity, preview: state.chat_preview,
    question: '跨会议保留的草稿', setQuestion: () => {}, sendingQuestion: false, setSendingQuestion: () => {},
  }));

  await call('chat.send', { meeting_id: id, question: '第一场会议的问题' });
  timers.shift()?.();
  const preview = state.chat_preview;
  check(preview && markup().includes(preview.text) && markup().includes('停止回答'), '等待回复时缺少预览或停止按钮');
  emit('chat.preview', { ...preview, revision: preview.revision - 1, text: '过时预览' });
  emit('chat.preview', { ...preview, request_id: 'wrong', revision: 20, text: '另一个请求' });
  check(state.chat_preview === preview, '旧修订或不同请求覆盖流式预览');
  await open('B');
  timers.shift()?.();
  check(state.chat_preview === null && !markup().includes('第一场会议的问题') && !markup().includes('停止回答') &&
    markup().includes('跨会议保留的草稿') && markup().includes(chatQuickQuestions[0]), '切换会议混入旧回答、丢失草稿或缺少空态快捷问题');
  await open('A');
  const resumed = await call('chat.list', {});
  check(resumed.preview?.revision === 2 && markup().includes(resumed.preview.text), '返回原会议没有恢复流式预览');
  check(visiblePreview('B', state.chat[1], resumed.preview) === '', '视图接收了错误会议的预览属性');
  await open('B');
  settle();
  check(state.chat.length === 0, '旧会议的最终回答出现在新会议');
  await open('A');
  check(state.chat[1]?.status === 'completed' && !state.chat_preview && markup().includes('加入笔记'), '原会议未恢复已完成的回答');

  const cancelled = await call('chat.send', { meeting_id: id, question: '稍后停止' });
  timers.shift()?.();
  check(await call('chat.cancel', { meeting_id: id, request_id: cancelled.request_id }), '无法停止当前请求');
  settle();
  const cancelledAnswer = state.chat.find(item => item.request_id === cancelled.request_id && item.role === 'assistant');
  check(cancelledAnswer?.status === 'cancelled' && !state.chat_preview && markup().includes('重新提问'), '取消后仍写入回复或无法重试');
  const retried = retryQuestion(state.chat, cancelled.request_id);
  check(retried === '稍后停止' && !answerState(cancelledAnswer).includes('请求 ID'), '取消文案或原问题归属不一致');
  const retry = await call('chat.send', { meeting_id: id, question: retried });
  settle();
  check(retry.request_id !== cancelled.request_id && state.chat.some(item => item.request_id === retry.request_id && item.role === 'assistant' && item.status === 'completed'), '重试未创建新的问答');
  const failed = await call('chat.send', { meeting_id: id, question: '#失败' });
  settle();
  check(!state.chat_preview && markup().includes(`请求 ID ${failed.request_id}`), '失败回复仍显示预览或缺少请求 ID');
  const interrupted = { ...cancelledAnswer, status: 'interrupted', error: '已中断' };
  check(answerState(interrupted) === '已中断', '中断状态显示了多余信息');
  check(!followsLatest({ scrollHeight: 1000, clientHeight: 500, scrollTop: 460 })
    && followsLatest({ scrollHeight: 1000, clientHeight: 500, scrollTop: 461 }), '跟随阈值与 WinUI 不一致');
  const enter = { key: 'Enter', ctrlKey: false, nativeEvent: { isComposing: false } };
  check(!isSendShortcut(enter) && isSendShortcut({ ...enter, ctrlKey: true })
    && !isSendShortcut({ ...enter, ctrlKey: true, nativeEvent: { isComposing: true } }), 'Ctrl + Enter、换行或输入法事件处理不一致');

  await expectFailure(() => call('chat.compress', { meeting_id: 'A' }), '问答轮数不足时仍可压缩');
  await call('chat.send', { meeting_id: id, question: '第三轮成功' }); settle();
  await call('chat.configure', { context_tokens: 8192 });
  await call('chat.configure', { api_profile_id: 'fixture', model: 'fixture-chat', reasoning_effort: 'high' });
  check(markup().includes('fixture-chat · 高'), '应用的问答模型与思考强度没有更新按钮');
  const emptyOptions = optionsLabel({ ...initial.configuration, api_profiles: [], selected_api_profile: '' });
  check(emptyOptions.label === '未配置 AI 连接' && emptyOptions.title.includes('设置 → AI 连接'), '无连接时未引导至设置→AI 连接');
  check((await call('chat.usage', { question: '草稿' })).context_tokens === 8192, '保存后未更新用量');
  await call('chat.compress', { meeting_id: 'A' }); settle();
  const saved = state.chat_context;
  check(saved.through_message > 0 && saved.summary && contextNotice(saved) === '早期聊天已压缩，原记录保留', '成功压缩没有推进检查点');
  await call('chat.send', { meeting_id: id, question: '#压缩失败' }); settle();
  const compression = await call('chat.compress', { meeting_id: 'A' }); settle();
  const failedContext = state.chat_context;
  check(compression.request_id === failedContext.request_id && failedContext.status === 'failed'
    && failedContext.through_message === saved.through_message && failedContext.summary === saved.summary
    && contextNotice(failedContext) === '模拟压缩聊天历史失败', '压缩失败替换了摘要或推进检查点');
  const cancelling = await call('chat.compress', { meeting_id: 'A' });
  await call('chat.cancel', { meeting_id: id, request_id: cancelling.request_id }); settle();
  const stopped = state.chat_context;
  check(stopped.status === 'cancelled' && stopped.through_message === saved.through_message && stopped.summary === saved.summary, '取消压缩仍推进了检查点');
  const messageCount = state.chat.length;
  await expectFailure(() => call('chat.context.reset', { meeting_id: 'B' }), '清除了其他会议的压缩状态');
  const reset = await call('chat.context.reset', { meeting_id: 'A' });
  check(!reset.summary && reset.through_message === 0 && reset.revision > saved.revision && state.chat.length === messageCount, '恢复上下文删除了原始消息或没有清除摘要');

  const profile: ApiProfile = { id: 'test', name: '预览连接', base_url: '  http://fixture.invalid/v1 ', api_key: ' fixture/catalog ', protocol: 'chat_completions', model: '', connection: 'http', executable: '' };
  const note: NoteEntry = { id: 'note', group_id: 'group', title: '', content: '', source_request_id: 'req', created_at: '', updated_at: '' };
  let extracted = false;
  const stub = (async (method: BackendMethod, params: Record<string, unknown>) => {
    if (method === 'profiles.models') {
      check(params.base_url === profile.base_url.trim() && params.protocol === profile.protocol && params.api_key === profile.api_key.trim(), 'HTTP 模型查询未使用保存配置的密钥');
      return ['model-fixture'];
    }
    if (method === 'profiles.agent_catalog') {
      check(params.connection === 'agy' && params.executable === 'fixture.exe' && params.include_models === false, 'CLI 配置查询参数不一致');
      return { executable: 'fixture.exe', default_model: 'fixture', models: [], warning: '' };
    }
    if (method === 'notes.from_chat') {
      check(params.meeting_id === 'A' && params.request_id === 'req', '笔记未绑定回复所在会议与请求');
      extracted = true;
      return note;
    }
    throw new Error('调用了未预期的局部桩');
  }) as typeof backend_call;
  check((await fetchProfileCatalog(profile, true, stub)).models[0]?.id === 'model-fixture', 'HTTP 模型列表没有投影');
  check((await fetchProfileCatalog({ ...profile, connection: 'agy', executable: ' fixture.exe ' }, false, stub)).default_model === 'fixture', 'CLI 默认模型没有投影');
  check(!profileError(new Error('读取失败 fixture/catalog fixture%2Fcatalog'), [profile]).includes('fixture'), '模型查询错误暴露了密钥');
  await addAnswerToNotes('A', 'req', stub, text => check(extracted && text === '已加入对应会议的笔记', '摘录成功提示不一致'));
  const copied: string[] = [];
  await copyAnswer('公式 \\( x^2 \\)\n\n```tex\ny^2\n```\n\n`$literal$`', async ({ text }) => { copied.push(text); return null; },
    text => check(copied.length && text === '已复制到剪贴板', '复制成功提示不一致'));
  check(copied[0] === '公式 $x^2$\n\n$$\ny^2\n$$\n\n`$literal$`', '剪贴板未保留 Markdown 或未规范 LaTeX');
  await checkUsage();
  return ['会议问答视图、跨会议流式预览和回答终态', '问答取消与重试、Ctrl + Enter、40 像素跟随阈值', '聊天用量去抖及错误反馈、压缩失败与取消保留检查点', 'HTTP 与 CLI 模型查询、按会议加入笔记、LaTeX 剪贴板'];
}
