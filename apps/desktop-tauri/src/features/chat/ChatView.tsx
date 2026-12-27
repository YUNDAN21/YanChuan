import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type Dispatch, type SetStateAction } from 'react';
import type { ChatContextState, ChatMessage, ChatPreview, Configuration, MeetingData } from '../../protocol/types';
import { backend_call } from '../../protocol/client';
import { clearActionError, run, showActionError } from '../../state/actions';
import { hasEdits } from '../corrections/selection';
import { InfoBar } from '../../ui/InfoBar';
import { ChatContextDialog } from './ChatContextDialog';
import { ChatOptions } from './ChatOptions';
import { useContextUsage } from './contextUsage';
import {
  addAnswerToNotes, answerState, canRetry, chatQuickQuestions, contextNotice, copyAnswer, defaultCapacity, errorText,
  followsLatest, isSendShortcut, numberText, pendingAnswer, retryQuestion, usageDescription, usageLevel, usagePercent, visiblePreview,
} from './chatLogic';

const Markdown = lazy(() => import('../../Markdown').then(module => ({ default: module.Markdown })));

export interface ChatViewProps {
  meeting: MeetingData | null;
  configuration: Configuration;
  connected: boolean;
  messages: ChatMessage[];
  activity: string;
  context: ChatContextState;
  preview: ChatPreview | null;
  question: string;
  setQuestion: Dispatch<SetStateAction<string>>;
  sendingQuestion: boolean;
  setSendingQuestion: (sending: boolean) => void;
  onSeekTime?: (seconds: number) => void;
}


export function ChatView(props: ChatViewProps) {
  return <MeetingChat key={props.meeting?.metadata.id ?? ''} {...props} />;
}

function MeetingChat({
  meeting, configuration, connected, messages, activity, context, preview,
  question, setQuestion, sendingQuestion, setSendingQuestion, onSeekTime,
}: ChatViewProps) {
  const meetingId = meeting?.metadata.id ?? null;
  const [contextOpen, setContextOpen] = useState(false);
  const [acting, setActing] = useState(false);
  const [error, setError] = useState('');
  const action = useRef(false);
  const mounted = useRef(true);
  const input = useRef<HTMLTextAreaElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const transcript = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const { usage, failed } = useContextUsage(meeting, connected, question, configuration, messages);
  const pending = pendingAnswer(messages);
  const compressing = context.status === 'compressing';
  const busy = Boolean(pending) || compressing;
  const canSend = connected && Boolean(meetingId) && !busy && !acting && !sendingQuestion;
  const notice = activity || contextNotice(context);
  const previewText = connected ? visiblePreview(meetingId, pending, preview) : '';
  const capacity = configuration.chat_context_tokens ?? defaultCapacity;
  const percent = usage ? usagePercent(usage) : 0;
  const level = usageLevel(usage);
  const usageHint = !connected ? '本地服务未连接，暂时无法查看上下文用量' : failed
    ? `上下文上限：${numberText(capacity)} token\n用量获取失败，点击调整上限`
    : usage ? usageDescription(usage) : '上下文用量，点击调整上下文长度';
  const seekTime = meetingId && onSeekTime ? onSeekTime : undefined;

  function follow() {
    if (following.current && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }

  useLayoutEffect(follow, [messages, previewText]);
  useEffect(() => {
    mounted.current = true;
    input.current?.focus();
    const observer = new ResizeObserver(follow);
    if (scroll.current) observer.observe(scroll.current);
    if (transcript.current) observer.observe(transcript.current);
    return () => {
      mounted.current = false;
      observer.disconnect();
    };
  }, []);
  useEffect(() => { if (!connected) setContextOpen(false); }, [connected]);

  async function perform(task: () => Promise<unknown>) {
    if (action.current) return;
    action.current = true;
    setActing(true);
    setError('');
    try { await task(); }
    catch (err) { if (mounted.current) setError(errorText(err)); }
    finally {
      action.current = false;
      if (mounted.current) setActing(false);
    }
  }

  function send(text: string, clearDraft: boolean) {
    if (!meetingId || !canSend || !text.trim()) return;
    const targetMeetingId = meetingId;
    clearActionError();
    void perform(async () => {
      if (clearDraft) setSendingQuestion(true);
      try {
        await backend_call('chat.send', { meeting_id: targetMeetingId, question: text });
        if (clearDraft) setQuestion(draft => draft === text ? '' : draft);
      } catch (err) {
        if (mounted.current) showActionError(errorText(err));
      } finally {
        if (clearDraft) setSendingQuestion(false);
      }
    });
  }

  function retry(requestId: string) {
    const text = retryQuestion(messages, requestId);
    if (text !== undefined) send(text, false);
  }

  function cancel() {
    const requestId = compressing ? context.request_id : pending?.request_id;
    if (!meetingId || !requestId) return;
    const targetMeetingId = meetingId;
    void perform(() => backend_call('chat.cancel', { meeting_id: targetMeetingId, request_id: requestId }));
  }

  function fillQuickQuestion(prompt: string) {
    setQuestion(previous => previous.trim() ? previous.trimEnd() + '\n' + prompt : prompt);
    requestAnimationFrame(() => {
      const field = input.current;
      if (!field) return;
      field.focus();
      field.setSelectionRange(field.value.length, field.value.length);
    });
  }

  return <section className="ft-chat-view" aria-label="会议问答">
    <div ref={scroll} className="ft-chat-content" aria-label="问答记录" onScroll={event => {
      following.current = followsLatest(event.currentTarget);
    }}>
      <div ref={transcript} className="ft-chat-history">
        {!messages.length && !previewText && <div className="ft-chat-empty">
          <i className="ui-glyph" aria-hidden="true">&#xE8F2;</i>
          <strong>{meetingId ? '本场会议问答' : '还没有打开会议'}</strong>
          <p>{meetingId
            ? '选择下方问题，编辑后发送。点击回答中的时间可查看原文。'
            : '打开会议记录或开始录制后即可提问。'}</p>
          {meetingId && <div className="ft-chat-prompts" role="group" aria-label="快捷问题">
            {chatQuickQuestions.map(prompt => <button key={prompt} type="button" className="ui-button ft-chat-prompt"
              onClick={() => fillQuickQuestion(prompt)}>{prompt}</button>)}
          </div>}
        </div>}
        {messages.map(message => message.role === 'user'
          ? <article className="ft-chat-message ft-chat-user" key={message.id}><div className="ft-chat-bubble">{message.text}</div></article>
          : <Answer key={message.id} message={message} canSend={canSend} canAddNote={connected && Boolean(meetingId)}
            onSeekTime={seekTime}
            onError={err => { if (mounted.current) setError(errorText(err)); }} retry={() => retry(message.request_id)}
            addNote={() => { if (meetingId) void run(() => addAnswerToNotes(meetingId, message.request_id)); }} />)}
        {previewText && <p className="ft-chat-preview">{previewText}</p>}
      </div>
    </div>
    {error && <div className="ft-chat-limited"><InfoBar onDismiss={() => setError('')}>{error}</InfoBar></div>}
    {messages.length > 0 && hasEdits(meeting) && <p className="ft-chat-limited correction-reminder">
      转写已修改，之前的回答保持不变。后续提问将使用更新后的转写。
    </p>}
    {notice && <div className="ft-chat-limited ft-chat-context-notice" role="status">{notice}</div>}
    <form className="ft-chat-limited ft-chat-composer" onSubmit={event => { event.preventDefault(); send(question, true); }}>
      <textarea className="ui-textarea ft-chat-input" aria-label="询问会议内容" rows={2} value={question}
        placeholder="输入有关本次会议的问题…  Ctrl + Enter 发送" ref={input}
        onChange={event => setQuestion(event.target.value)} onKeyDown={event => {
          if (isSendShortcut(event)) {
            event.preventDefault();
            send(question, true);
          }
        }} />
      <div className="ft-chat-controls">
        <ChatOptions configuration={configuration} connected={connected} />
        <button type="button" className="ui-button ft-chat-usage" data-usage-level={level} disabled={!connected}
          aria-label={usageHint} title={usageHint} onClick={() => setContextOpen(true)}>
          <span aria-hidden="true" className={`ft-chat-ring${level === 'over' ? ' ft-chat-ring-over' : level === 'warning' ? ' ft-chat-ring-warning' : ''}${compressing ? ' ft-chat-ring-busy' : ''}`}>
            <span style={{ '--usage': `${percent}%` } as CSSProperties} />
          </span>
          {usage && <span>{numberText(percent)}%</span>}
        </button>
        {busy && <button type="button" className="ui-button ft-chat-round" disabled={!connected || acting} title="停止回答" aria-label="停止回答" onClick={cancel}>
          <span className="stop-square" aria-hidden="true" />
        </button>}
        <button type="submit" className="ui-button accent ft-chat-round" disabled={!canSend} title="发送 · Ctrl + Enter" aria-label="发送">
          <i className="ui-glyph" aria-hidden="true">&#xE74A;</i>
        </button>
      </div>
    </form>
    {contextOpen && connected && <ChatContextDialog capacity={capacity} context={context} meetingId={meetingId} question={question} busy={busy || acting} onClose={() => setContextOpen(false)} />}
  </section>;
}

function Answer({ message, canSend, canAddNote, retry, addNote, onError, onSeekTime }: {
  message: ChatMessage; canSend: boolean; canAddNote: boolean;
  retry: () => void; addNote: () => void; onError: (error: unknown) => void;
  onSeekTime?: (seconds: number) => void;
}) {
  const hasText = Boolean(message.text.trim());
  const completed = message.status === 'completed' && hasText;
  const state = answerState(message);
  return <article className="ft-chat-message">
    <div className="ft-chat-message-heading"><span className="brand-mark" aria-hidden="true"><b /><b /><b /></span><strong>会议助手</strong><span>{message.model}</span></div>
    {hasText && <Suspense fallback={<p className="muted">正在显示内容…</p>}><Markdown text={message.text} onError={onError} onSeekTime={onSeekTime} /></Suspense>}
    {message.status === 'pending' && <p className="ft-chat-pending" role="status"><span className="spinner" aria-hidden="true" />{state}</p>}
    {canRetry(message) && <p className="ft-chat-answer-state">{state}</p>}
    {(completed || canRetry(message)) && <div className="ft-chat-answer-actions">
      {completed && <>
        <button type="button" className="ui-button" title="复制整条回复（含 LaTeX 公式）" aria-label="复制整条回复" onClick={() => void run(() => copyAnswer(message.text))}>
          <i className="ui-glyph" aria-hidden="true">&#xE8C8;</i>复制
        </button>
        <button type="button" className="ui-button" disabled={!canAddNote} title="加入当前会议笔记" onClick={addNote}>
          <i className="ui-glyph" aria-hidden="true">&#xE70B;</i>加入笔记
        </button>
      </>}
      {canRetry(message) && <button type="button" className="ui-button" disabled={!canSend} title="重新提问" onClick={retry}>
        <i className="ui-glyph" aria-hidden="true">&#xE72C;</i>重试
      </button>}
    </div>}
  </article>;
}
