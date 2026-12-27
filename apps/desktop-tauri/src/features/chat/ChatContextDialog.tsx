import { useEffect, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { ChatContextState, ChatContextUsage } from '../../protocol/types';
import { Modal } from '../../ui/Modal';
import { capacityValue, errorText, minimumCapacity, usageDescription } from './chatLogic';

interface Props {
  capacity: number;
  context: ChatContextState;
  meetingId: string | null;
  question: string;
  busy: boolean;
  onClose: () => void;
}

export function ChatContextDialog({ capacity, context, meetingId, question, busy, onClose }: Props) {
  const [input, setInput] = useState(String(capacity));
  const [usage, setUsage] = useState<ChatContextUsage>();
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    let current = true;
    void (async () => {
      try {
        const next = await backend_call('chat.usage', { question });
        if (!current) return;
        if ((next.meeting_id ?? null) !== meetingId) throw new Error('会议已切换，请重新打开上下文设置');
        setUsage(next);
      } catch (error) {
        if (current) setError(errorText(error));
      } finally {
        if (current) setLoading(false);
      }
    })();
    return () => { current = false; };
  }, [meetingId, question]);

  async function apply(action: 'save' | 'compress' | 'reset') {
    if (saving || !usage) return;
    if (action !== 'save' && (!meetingId || busy)) return;
    setSaving(true);
    setError('');
    try {
      if (action === 'reset' && meetingId) await backend_call('chat.context.reset', { meeting_id: meetingId });
      else {
        await backend_call('chat.configure', { context_tokens: capacityValue(input) });
        if (action === 'compress' && meetingId) await backend_call('chat.compress', { meeting_id: meetingId });
      }
      onClose();
    } catch (error) { setError(errorText(error)); }
    finally { setSaving(false); }
  }

  return <Modal title="上下文设置" className="ft-chat-context-dialog" busy={saving} onClose={() => { if (!saving) onClose(); }}
    footer={<>
      <button type="button" className="ui-button accent" disabled={saving || !usage} onClick={() => void apply('save')}>保存</button>
      <button type="button" className="ui-button" disabled={saving || !meetingId || busy || !usage?.can_compress} onClick={() => void apply('compress')}>保存并压缩</button>
      <button type="button" className="ui-button" disabled={saving} onClick={onClose}>取消</button>
    </>}>
    <div className="ft-chat-context-body">
      {loading ? <span className="spinner" role="status" aria-label="正在获取上下文用量" /> : usage && <p className="ft-chat-usage-description">{usageDescription(usage)}</p>}
      <label>上下文上限（token）
        <input data-modal-focus className="ui-input" type="number" min={minimumCapacity} max={2147483647} step={1}
          value={input} onChange={event => setInput(event.target.value)} disabled={saving} />
      </label>
      <p className="muted">当前问答模型将较早的对话压缩为摘要，最近两轮保留全文。完整记录可随时恢复。</p>
      <p className="muted">回答时会查找相关发言。涉及整场会议的问题将分段查阅原文，不影响转写和导出文件。</p>
      {context.summary && <details><summary className="ui-summary">查看聊天历史摘要</summary><p className="ft-chat-history-summary">{context.summary}</p></details>}
      <button type="button" className="ui-button" disabled={saving || !usage || !meetingId || !context.summary || busy}
        onClick={() => void apply('reset')}>恢复完整聊天历史</button>
      {error && <p className="ft-chat-dialog-error" role="alert">{error}</p>}
    </div>
  </Modal>;
}
