import { backend_call, clipboard_write } from '../../protocol/client';
import type { ApiProfile, ChatContextState, ChatContextUsage, ChatMessage, ChatPreview, Configuration } from '../../protocol/types';
import { notify } from '../../state/actions';

export const defaultCapacity = 272000;
export const minimumCapacity = 8192;
export const usageDelay = 350;

export const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);

export function isSendShortcut(event: { key: string; ctrlKey: boolean; nativeEvent: { isComposing: boolean } }) {
  return event.key === 'Enter' && event.ctrlKey && !event.nativeEvent.isComposing;
}

export function pendingAnswer(messages: ChatMessage[]) {
  return messages.find(message => message.role === 'assistant' && message.status === 'pending');
}

export function visiblePreview(meetingId: string | null, pending: ChatMessage | undefined, preview: ChatPreview | null) {
  return preview && preview.meeting_id === meetingId && preview.request_id === pending?.request_id ? preview.text : '';
}

export const canRetry = (message: ChatMessage) =>
  message.role === 'assistant' && ['failed', 'cancelled', 'interrupted'].includes(message.status);

export function answerState(message: ChatMessage) {
  if (message.status === 'pending') return '正在阅读会议并回答…';
  if (message.status === 'failed') return `${message.error ?? ''}\n请求 ID ${message.request_id}`;
  return canRetry(message) ? message.error : '';
}

export function retryQuestion(messages: ChatMessage[], requestId: string) {
  return messages.find(message => message.role === 'user' && message.request_id === requestId)?.text;
}

export function contextNotice(context: ChatContextState) {
  if (context.status === 'compressing') return '正在压缩聊天历史…';
  return context.error || (context.summary ? '早期聊天已压缩，原记录保留' : '');
}

export function numberText(value: number, digits = 0) {
  const options = { minimumFractionDigits: digits, maximumFractionDigits: digits, roundingMode: 'halfEven' };
  return value.toLocaleString('zh-CN', options);
}

export function usagePercent(usage: ChatContextUsage) {
  return usage.context_tokens > 0 ? Math.max(0, Math.min(100, 100 * usage.total_tokens / usage.context_tokens)) : 0;
}

export function usageDescription(usage: ChatContextUsage) {
  const n = (value = 0) => numberText(value);
  const lines = [
    `上下文预计占用：${n(usage.total_tokens)} / ${n(usage.context_tokens)} token（${numberText(usagePercent(usage), 1)}%）`,
    `输入约 ${n(usage.estimated_tokens)}，预留回答 ${n(usage.reserved_tokens)}`,
    `${usage.retrieval_mode ? '会议索引' : '会议原文'}约 ${n(usage.meeting_tokens)}，聊天约 ${n(usage.history_tokens)}，问题约 ${n(usage.question_tokens)}`,
  ];
  if (usage.retrieval_mode) lines.push(`原文约 ${n(usage.source_tokens)}（按需读取，不计入固定上下文），预留查阅 ${n(usage.tool_tokens)}`);
  else if (usage.source_tokens) lines.push(`完整原文约 ${n(usage.source_tokens)}，本次一次提交`);
  lines.push(usage.over_budget ? '已超出上限，可压缩聊天历史或调整容量' : '点击管理聊天压缩和容量');
  return lines.join('\n');
}

export function capacityValue(value: string) {
  const capacity = Number(value);
  if (!Number.isInteger(capacity) || capacity < minimumCapacity || capacity > 2147483647) {
    throw new Error('请输入有效的整数容量');
  }
  return capacity;
}

export function followsLatest({ scrollHeight, clientHeight, scrollTop }: Pick<HTMLElement, 'scrollHeight' | 'clientHeight' | 'scrollTop'>) {
  return scrollHeight - clientHeight - scrollTop < 40;
}

export const efforts = [
  ['default', '默认'], ['none', '关闭'], ['low', '低'], ['medium', '中'],
  ['high', '高'], ['xhigh', '超高'], ['max', '最高'],
] as const;

export const isAgent = (profile?: ApiProfile) => profile?.connection === 'codex' || profile?.connection === 'agy';

export function selectedProfile(configuration: Configuration) {
  const id = configuration.chat_api_profile ?? configuration.selected_api_profile;
  return configuration.api_profiles.find(profile => profile.id === id);
}

export function optionsLabel(configuration: Configuration) {
  const profile = selectedProfile(configuration);
  const model = configuration.chat_model?.trim() ? configuration.chat_model : profile?.model;
  const name = model?.trim() ? model : profile && isAgent(profile) ? `${profile.name}（默认模型）` : '';
  const effort = efforts.find(([id]) => id === configuration.chat_reasoning_effort)?.[1] ?? '默认';
  return { label: name ? `${name} · ${effort}` : effort, title: `模型：${name || '未选择'}\n思考强度：${effort}` };
}

export async function fetchCatalog(profile: ApiProfile, includeModels: boolean, call = backend_call) {
  if (isAgent(profile)) {
    return call('profiles.agent_catalog', { connection: profile.connection, executable: profile.executable?.trim() ?? '', include_models: includeModels });
  }
  const models = await call('profiles.models', { base_url: profile.base_url?.trim() ?? '', api_key: profile.api_key?.trim() ?? '', protocol: profile.protocol ?? 'chat_completions' });
  return { executable: '', default_model: '', models: models.map(id => ({ id, label: id })), warning: '' };
}

export async function addAnswerToNotes(meetingId: string, requestId: string, call = backend_call, showNotice = notify) {
  await call('notes.from_chat', { meeting_id: meetingId, request_id: requestId });
  showNotice('已加入对应会议的笔记');
}

export async function copyAnswer(text: string, write = clipboard_write, showNotice = notify) {
  const { formatClipboard } = await import('../../Markdown');
  await write({ text: formatClipboard(text) });
  showNotice('已复制到剪贴板');
}
