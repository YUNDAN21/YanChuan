import type { BrowserMockSource, EmitMockEvent, RegisterMock } from '../../dev/mock';
import { initial } from '../../model';
import { backend_call } from '../../protocol/client';
import type { ChatContextState, ChatMessage, ChatPreview, Configuration } from '../../protocol/types';
import { defaultCapacity, minimumCapacity } from './chatLogic';

const answer = '## 会议结论\n\n原文提到交易几乎停滞（00:00:00 — 00:00:04）。\n\n行内公式 \\(x_i^2\\)，另有显示公式：\n\n$$\nE=mc^2\n$$';
const idle: ChatContextState = { summary: '', through_message: 0, model: '', updated_at: '', status: 'idle', error: '', request_id: '', revision: 0 };

interface Conversation {
  messages: ChatMessage[];
  context: ChatContextState;
  preview: ChatPreview | null;
}

interface MockDependencies {
  currentMeeting: () => Promise<string | null>;
  configuration: () => Promise<Configuration>;
  schedule: (task: () => void, delay: number) => void;
}

const defaults: MockDependencies = {
  currentMeeting: async () => typeof window === 'undefined' ? 'preview-1' : (await backend_call('snapshot')).meeting?.metadata.id ?? null,
  configuration: async () => typeof window === 'undefined' ? initial.configuration : backend_call('configuration.get'),
  schedule: (task, delay) => { setTimeout(task, delay); },
};

export function registerBrowserMocks(register: RegisterMock, source: BrowserMockSource) {
  registerMocks(register, { ...defaults, currentMeeting: async () => source.meeting()?.metadata.id ?? null,
    configuration: async () => source.configuration() });
}

function message(id: number, requestId: string, role: string, status: string, text: string): ChatMessage {
  return { id, request_id: requestId, role, status, text, error: '', model: role === 'assistant' ? '本地测试响应' : '', created_at: '', through_entry: 0 };
}

export function registerMocks(register: RegisterMock, dependencies = defaults) {
  const meetings = new Map<string, Conversation>();
  const overrides: Partial<Configuration> = {};
  let counter = 0;

  function conversation(id: string) {
    let record = meetings.get(id);
    if (!record) {
      const messages = id === 'preview-1' ? [
        message(1, 'preview-q', 'user', 'completed', '原文主要说了什么？请简短回答，并引用时间戳。'),
        message(2, 'preview-q', 'assistant', 'completed', answer),
      ] : [];
      record = { messages, context: { ...idle }, preview: null };
      meetings.set(id, record);
    }
    return record;
  }

  const pending = (record: Conversation) => record.messages.find(item => item.status === 'pending');
  const compressing = (record: Conversation) => record.context.status === 'compressing';
  const canCompress = (record: Conversation) => record.messages.filter(item => item.role === 'assistant'
    && item.status === 'completed' && item.id > record.context.through_message).length > 2;

  const payload = (id: string, record: Conversation) => {
    const requestId = pending(record)?.request_id ?? (compressing(record) ? record.context.request_id : '');
    return structuredClone({ meeting_id: id, ...record, activity_request_id: requestId, activity: '' });
  };

  function update(emit: EmitMockEvent, id: string, record: Conversation) {
    emit('chat.updated', payload(id, record));
  }

  async function current(expected?: string) {
    const id = await dependencies.currentMeeting();
    if (expected !== undefined && id !== expected) throw new Error('会议已切换，请重新打开上下文设置');
    if (!id) throw new Error('请先打开或开始会议');
    return { id, record: conversation(id) };
  }

  register('chat.list', async (_params, _emit, meetingId) => {
    const id = meetingId ?? await dependencies.currentMeeting();
    return id ? payload(id, conversation(id)) : { meeting_id: null, messages: [], context: { ...idle }, preview: null };
  });

  register('chat.usage', async ({ question }) => {
    const id = await dependencies.currentMeeting();
    const record = id ? conversation(id) : undefined;
    const questionTokens = question?.trim().length ?? 0;
    const capacity = overrides.chat_context_tokens ?? (await dependencies.configuration()).chat_context_tokens ?? defaultCapacity;
    const history = record?.messages.filter(item => item.id > record.context.through_message)
      .reduce((sum, item) => sum + item.text.length, record.context.summary.length) ?? 0;
    const source = id ? 16384 : 0;
    const retrievalMode = source + history + questionTokens + 4096 > capacity;
    const input = (retrievalMode ? 1024 : source) + history + questionTokens;
    const total = input + 4096 + (retrievalMode ? 2048 : 0);
    return { meeting_id: id, estimated_tokens: input, reserved_tokens: 4096, total_tokens: total,
      context_tokens: capacity, over_budget: total > capacity, meeting_tokens: retrievalMode ? 1024 : source,
      history_tokens: history, question_tokens: questionTokens, can_compress: Boolean(record && canCompress(record)),
      compressed: Boolean(record?.context.summary), source_tokens: source, tool_tokens: retrievalMode ? 2048 : 0, retrieval_mode: retrievalMode };
  });

  register('chat.configure', async (params, emit) => {
    if (params.context_tokens != null) {
      if (!Number.isInteger(params.context_tokens) || params.context_tokens < minimumCapacity) throw new Error('请输入有效的整数容量');
      overrides.chat_context_tokens = params.context_tokens;
    }
    if (params.api_profile_id !== undefined) overrides.chat_api_profile = params.api_profile_id;
    if (params.model !== undefined) overrides.chat_model = params.model;
    if (params.reasoning_effort !== undefined) overrides.chat_reasoning_effort = params.reasoning_effort;
    emit('configuration', { ...await dependencies.configuration(), ...overrides });
    return true;
  });

  register('chat.send', async ({ question }, emit) => {
    const { id, record } = await current();
    if (!question.trim()) throw new Error('请输入问题');
    if (pending(record) || compressing(record)) throw new Error('当前会议已有问答任务');
    const requestId = `preview-chat-${++counter}`;
    const firstId = (record.messages[record.messages.length - 1]?.id ?? 0) + 1;
    const reply = message(firstId + 1, requestId, 'assistant', 'pending', '');
    reply.model = overrides.chat_model || reply.model;
    record.messages.push(message(firstId, requestId, 'user', 'completed', question), reply);
    update(emit, id, record);
    for (const [revision, text] of [[1, '正在查阅会议原文…'], [2, '原文提到交易几乎停滞（00:00:00 — 00:00:04）。']] as const) {
      dependencies.schedule(() => {
        if (reply.status !== 'pending') return;
        record.preview = { meeting_id: id, request_id: requestId, revision, text };
        emit('chat.preview', record.preview);
      }, revision * 600);
    }
    dependencies.schedule(() => {
      if (reply.status !== 'pending') return;
      const failed = question.trim() === '#失败';
      reply.status = failed ? 'failed' : 'completed';
      reply.error = failed ? '模拟回答失败' : '';
      reply.text = failed ? '' : answer;
      record.preview = null;
      update(emit, id, record);
    }, 6000);
    return { meeting_id: id, request_id: requestId, estimated_tokens: question.trim().length };
  });

  register('chat.cancel', async ({ request_id }, emit) => {
    const id = await dependencies.currentMeeting();
    if (!id) return false;
    const record = conversation(id);
    const reply = pending(record);
    if (reply && (!request_id || request_id === reply.request_id)) {
      reply.status = 'cancelled';
      reply.error = '已停止回答';
      record.preview = null;
    } else if (compressing(record) && (!request_id || request_id === record.context.request_id)) {
      record.context = { ...record.context, revision: record.context.revision + 1, status: 'cancelled', error: '已取消压缩' };
    } else return false;
    update(emit, id, record);
    return true;
  });

  register('chat.compress', async ({ meeting_id }, emit) => {
    const { id, record } = await current(meeting_id);
    if (pending(record) || compressing(record)) throw new Error('当前会议已有问答任务');
    if (!canCompress(record)) throw new Error('没有可压缩的聊天历史');
    const requestId = `preview-compress-${++counter}`;
    record.context = { ...record.context, status: 'compressing', request_id: requestId, error: '', revision: record.context.revision + 1 };
    update(emit, id, record);
    dependencies.schedule(() => {
      if (!compressing(record) || record.context.request_id !== requestId) return;
      const completed = record.messages.filter(item => item.role === 'assistant' && item.status === 'completed');
      const request = record.messages[record.messages.length - 2];
      const result = request?.text.trim() === '#压缩失败'
        ? { status: 'failed', error: '模拟压缩聊天历史失败' }
        : { status: 'completed', summary: '已讨论会议结论、关键时间点和后续事项。', through_message: completed[completed.length - 3].id };
      record.context = { ...record.context, ...result, revision: record.context.revision + 1 };
      update(emit, id, record);
    }, 3000);
    return { meeting_id: id, request_id: requestId };
  });

  register('chat.context.reset', async ({ meeting_id }, emit) => {
    const { id, record } = await current(meeting_id);
    if (pending(record) || compressing(record)) throw new Error('当前会议已有问答任务');
    record.context = { ...idle, revision: record.context.revision + 1 };
    update(emit, id, record);
    return { ...record.context };
  });
}
