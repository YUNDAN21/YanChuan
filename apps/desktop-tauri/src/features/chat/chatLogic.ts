import { backend_call, clipboard_write } from '../../protocol/client';
import type { ApiProfile, ChatContextState, ChatMessage, ChatPreview, Configuration } from '../../protocol/types';
import { notify } from '../../state/actions';

export {
  chatQuickQuestions, numberText, usageDescription, usageLevel, usagePercent, usageWarningThreshold,
  type UsageLevel,
} from './usageLogic';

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
  if (message.status === 'pending') return '正在查阅会议记录…';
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
  if (!profile && !configuration.api_profiles.length) {
    return { label: '未配置 AI 连接', title: '请先在「设置 → AI 连接」中配置连接' };
  }
  const model = configuration.chat_model?.trim() ? configuration.chat_model : profile?.model;
  const name = model?.trim() ? model : profile && isAgent(profile) ? `${profile.name}（默认模型）` : '';
  const effort = efforts.find(([id]) => id === configuration.chat_reasoning_effort)?.[1] ?? '默认';
  const connection = profile && configuration.api_profiles.length > 1 ? profile.name + " · " : "";
  return { label: name ? `${connection}${name} · ${effort}` : effort, title: `模型：${connection}${name || '未选择'}\n思考强度：${effort}` };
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
