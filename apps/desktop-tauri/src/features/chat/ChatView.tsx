import { lazy, Suspense } from 'react';
import type { ChatContextState, ChatMessage, ChatPreview, Configuration, MeetingData } from '../../protocol/types';
import { clipboard_write } from '../../protocol/client';
import { notify, run } from '../../state/actions';

const Markdown = lazy(() => import('../../Markdown').then(module => ({ default: module.Markdown })));

export interface ChatViewProps {
  meeting: MeetingData | null;
  configuration: Configuration;
  connected: boolean;
  messages: ChatMessage[];
  activity: string;
  context: ChatContextState;
  preview: ChatPreview | null;
}

async function copyAnswer(text: string) {
  const { formatClipboard } = await import('../../Markdown');
  await clipboard_write({ text: formatClipboard(text) });
  notify('已复制到剪贴板');
}

export function ChatView({ messages, activity }: ChatViewProps) {
  return <div className="ft-chat-content" aria-label="会议问答">
    {messages.map(message => <article className={`ft-chat-message ${message.role === 'user' ? 'ft-chat-user' : ''}`} key={message.id}>
      {message.role === 'user' ? <div className="ft-chat-bubble">{message.text}</div> : <>
        <div className="ft-chat-message-heading"><span className="brand-mark" aria-hidden="true"><b /><b /><b /></span><strong>会议助手</strong><span>{message.model}</span></div>
        {message.text && <Suspense fallback={<p className="muted">正在显示内容…</p>}>
          <Markdown text={message.text} onError={error => { void run(() => { throw error; }); }} />
        </Suspense>}
        {message.status === 'pending' && <p className="muted">{activity || '正在阅读会议并回答…'}</p>}
        {['failed', 'cancelled', 'interrupted'].includes(message.status) &&
          <p className="muted">{message.error}{message.status === 'failed' && <><br />请求 ID {message.request_id}</>}</p>}
        {message.status === 'completed' && message.text.trim() &&
          <button className="ui-button ft-chat-copy" title="复制整条回复（含 LaTeX 公式）" onClick={() => void run(() => copyAnswer(message.text))}>
            <i className="ui-glyph" aria-hidden="true"></i>复制
          </button>}
      </>}
    </article>)}
    {!messages.length && <div className="ft-chat-empty">
      <i className="ui-glyph" aria-hidden="true"></i><strong>还没有问答记录</strong><p>打开会议后可查看已保存的问答。</p>
    </div>}
  </div>;
}
