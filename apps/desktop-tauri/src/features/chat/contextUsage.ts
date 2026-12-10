import { useEffect, useRef, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { ChatContextUsage, ChatMessage, Configuration, MeetingData } from '../../protocol/types';
import { subscribeEvent } from '../../state/events';
import { usageDelay } from './chatLogic';

export function createUsageRefresh(
  meetingId: string | null,
  read: (question: string) => Promise<ChatContextUsage>,
  receive: (usage: ChatContextUsage) => void,
  fail: () => void,
) {
  let revision = 0;
  let question = '';
  let running = false;
  let disposed = false;
  let timer: ReturnType<typeof setTimeout>;

  const queue = () => {
    clearTimeout(timer);
    timer = setTimeout(refresh, usageDelay);
  };

  async function refresh() {
    if (disposed || running) return;
    const requested = revision;
    running = true;
    try {
      const usage = await read(question);
      if (!disposed && requested === revision && (usage.meeting_id ?? null) === meetingId) receive(usage);
    } catch {
      if (!disposed && requested === revision) fail();
    } finally {
      running = false;
      if (!disposed && requested !== revision) queue();
    }
  }

  return {
    schedule(draft: string) {
      if (disposed) return;
      question = draft;
      revision++;
      queue();
    },
    dispose() { disposed = true; clearTimeout(timer); },
  };
}

export function useContextUsage(meeting: MeetingData | null, connected: boolean, question: string,
  configuration: Configuration, messages: ChatMessage[]) {
  const meetingId = meeting?.metadata.id ?? null;
  const [usage, setUsage] = useState<ChatContextUsage>();
  const [failed, setFailed] = useState(false);
  const refresh = useRef<ReturnType<typeof createUsageRefresh>>(undefined);
  const draft = useRef(question);

  useEffect(() => {
    if (!connected) { setUsage(undefined); setFailed(false); return; }
    const updater = createUsageRefresh(meetingId, question => backend_call('chat.usage', { question }),
      usage => { setUsage(usage); setFailed(false); }, () => setFailed(true));
    refresh.current = updater;
    const schedule = () => updater.schedule(draft.current);
    const stop = [
      subscribeEvent('chat.updated', event => { if (event.meeting_id === meetingId) schedule(); }),
      subscribeEvent('state', schedule),
      subscribeEvent('summary.summary', schedule),
      subscribeEvent('transcript', schedule),
      subscribeEvent('disconnected', updater.dispose),
    ];
    return () => { updater.dispose(); refresh.current = undefined; stop.forEach(unsubscribe => unsubscribe()); };
  }, [connected, meetingId]);

  // Snapshot and chat.list refreshes also flow in through these props.
  useEffect(() => {
    draft.current = question;
    refresh.current?.schedule(question);
  }, [question, connected, configuration, meeting, messages]);

  return { usage: connected ? usage : undefined, failed: connected && failed };
}
