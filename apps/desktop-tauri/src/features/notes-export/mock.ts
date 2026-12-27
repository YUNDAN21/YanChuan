import type { BrowserMockSource, EmitMockEvent, RegisterMock } from '../../dev/mock';
import { initial, time } from '../../model';
import { backend_call } from '../../protocol/client';
import type { ChatMessage, Configuration, MeetingData, NoteEntry, NoteGroup, SummaryEntry } from '../../protocol/types';

interface MockSource {
  meeting: (id?: string) => Promise<MeetingData | null>;
  configuration: () => Promise<Configuration>;
  chat: (meetingId: string) => Promise<ChatMessage[]>;
  summaryError?: string;
  exportError?: string;
  summaryDelay: number;
  projectSummaryEvents?: boolean;
}

const browserSource: MockSource = {
  meeting: async () => typeof window === 'undefined' ? null : (await backend_call('snapshot')).meeting,
  configuration: async () => typeof window === 'undefined' ? initial.configuration : backend_call('configuration.get'),
  chat: async meetingId => {
    if (typeof window === 'undefined') return [];
    const chat = await backend_call('chat.list');
    return chat.meeting_id === meetingId ? chat.messages : [];
  },
  summaryError: typeof location !== 'undefined' && new URLSearchParams(location.search).has('summary-error') ? '总结失败' : '',
  exportError: typeof location !== 'undefined' && new URLSearchParams(location.search).has('export-error')
    ? '会议内容已保存，导出文件写入失败；请检查目录权限或磁盘空间后重试导出。' : '',
  summaryDelay: 650,
};

export function registerBrowserMocks(register: RegisterMock, source: BrowserMockSource) {
  registerMocks(register, { ...browserSource, ...source, meeting: async id => source.meeting(id),
    configuration: async () => source.configuration(), chat: async id => (await source.chat(id)).messages,
    projectSummaryEvents: true });
}

const newest = <T extends { id: string; updated_at: string }>(a: T, b: T) =>
  b.updated_at.localeCompare(a.updated_at) || a.id.localeCompare(b.id);

function noteTitle(value: string) {
  if (!value.trim() || /[\r\n]/.test(value)) throw new Error('名称须为非空单行文字');
  return value.trim();
}

export function registerMocks(register: RegisterMock, source: MockSource = browserSource) {
  const groups = new Map<string, NoteGroup>();
  const notes = new Map<string, NoteEntry>();
  const meetingTitles = new Map<string, string>();
  const summaries = new Map<string, SummaryEntry[]>();
  const running = new Set<string>();
  let nextId = 0;

  async function currentMeeting() {
    const meeting = await source.meeting();
    if (meeting) meetingTitles.set(meeting.metadata.id, meeting.metadata.title);
    return meeting;
  }

  function groupFor(id: string) {
    const group = groups.get(id);
    if (!group) throw new Error('笔记分组不存在');
    return group;
  }

  function noteFor(id: string) {
    const note = notes.get(id);
    if (!note) throw new Error('笔记不存在');
    return note;
  }

  function groupNotes(id: string) {
    return [...notes.values()].filter(note => note.group_id === id).sort(newest);
  }

  function createGroup(title: string, meetingId: string | null = null) {
    const now = new Date().toISOString();
    const group: NoteGroup = { id: `preview-group-${++nextId}`, title: noteTitle(title),
      meeting_id: meetingId, created_at: now, updated_at: now };
    groups.set(group.id, group);
    return group;
  }

  function meetingGroup(meetingId: string) {
    const existing = [...groups.values()].find(group => group.meeting_id === meetingId);
    if (existing) return existing;
    const title = meetingTitles.get(meetingId);
    if (!title) throw new Error('来源会议不存在');
    return createGroup(title, meetingId);
  }

  function createNote(group: NoteGroup, title: string, content: string, sourceRequestId: string | null = null) {
    const now = new Date().toISOString();
    const note: NoteEntry = { id: `preview-note-${++nextId}`, group_id: group.id, title: noteTitle(title),
      content, source_request_id: sourceRequestId, created_at: now, updated_at: now };
    notes.set(note.id, note);
    groups.set(group.id, { ...group, updated_at: now });
    return note;
  }

  function changed<T>(emit: EmitMockEvent, action: string, value: T): T {
    emit('notes.changed', { action });
    return structuredClone(value);
  }

  register('schedule.set', async ({ minutes, automatic }, emit) => {
    if (!Number.isInteger(minutes)) throw new Error('总结间隔须为整数分钟');
    if (minutes < 1 || minutes > 120) throw new Error('自动总结间隔须为 1–120 分钟');
    emit('configuration', { ...await source.configuration(), interval_minutes: minutes, automatic_summary: automatic });
    return true;
  });
  register('meetings.content', async ({ kind = 'all' }) => {
    const meeting = await currentMeeting();
    if (!meeting) throw new Error('请先打开会议');
    const parts = [`# ${meeting.metadata.title}\n\n开始时间：${meeting.metadata.started_at}`];
    if (kind !== 'summaries') {
      const transcript = meeting.entries.map(entry =>
        `[${time(entry.start_seconds)}–${time(entry.end_seconds)}] ${entry.text}`);
      parts.push('## 会议转写\n\n' + transcript.join('\n\n'));
    }
    if (kind !== 'transcript') {
      const summary = [...meeting.summaries, ...(summaries.get(meeting.metadata.id) ?? [])].map(entry =>
        `### ${time(entry.start_seconds)}–${time(entry.end_seconds)}\n\n${entry.text}`);
      parts.push('## 分时段总结\n\n' + summary.join('\n\n'));
    }
    return { text: parts.join('\n\n') + '\n' };
  });
  register('meetings.export', async (_params, emit) => {
    const meeting = await currentMeeting();
    if (!meeting) throw new Error('请先打开会议');
    emit('summary.export', '', meeting.metadata.id);
    return { success: true, error: '' };
  });
  register('summary.request', async (_params, emit) => {
    const meeting = await currentMeeting();
    if (!meeting) return false;
    const id = meeting.metadata.id;
    const saved = summaries.get(id) ?? [];
    const cursor = Math.max(meeting.metadata.summary_cursor ?? 0,
      ...[...meeting.summaries, ...saved].map(summary => summary.last_entry));
    const entries = meeting.entries.filter(entry => entry.id > cursor);
    if (!entries.length || running.has(id)) return false;
    const first = entries[0], last = entries[entries.length - 1];
    running.add(id);
    emit('summary.busy', true, id);
    setTimeout(() => {
      void (async () => {
        const focus = source.projectSummaryEvents || (await currentMeeting())?.metadata.id === id;
        if (source.summaryError) {
          if (focus) emit('summary.error', source.summaryError, id);
        } else {
          const summary: SummaryEntry = {
            id: Math.max(0, ...[...meeting.summaries, ...saved].map(entry => entry.id)) + 1,
            first_entry: first.id, last_entry: last.id, start_seconds: first.start_seconds, end_seconds: last.end_seconds,
            text: '## 会议结论\n\n' + entries.map(entry => '- ' + entry.text).join('\n'),
            model: '', created_at: new Date().toISOString(),
          };
          if (!source.projectSummaryEvents) summaries.set(id, [...saved, summary]);
          if (focus) {
            emit('summary.summary', summary, id);
            emit('summary.export', source.exportError ?? '', id);
          }
        }
        if (focus) emit('summary.busy', false, id);
      })().catch(() => {
        emit('summary.error', '总结失败', id);
        emit('summary.busy', false, id);
      }).finally(() => running.delete(id));
    }, source.summaryDelay);
    return true;
  });

  register('notes.tree', () => [...groups.values()].sort(newest).map(({ id, title }) => ({
    group: { id, title }, notes: groupNotes(id).map(({ id, title }) => ({ id, title })),
  })));
  register('notes.groups', () => [...groups.values()].sort(newest)
    .map(group => ({ ...group, note_count: groupNotes(group.id).length })));
  register('notes.list', ({ group_id }) => { groupFor(group_id); return structuredClone(groupNotes(group_id)); });
  register('notes.group.create', ({ title }, emit) => changed(emit, 'group.create', createGroup(title)));
  register('notes.group.rename', ({ group_id, title }, emit) => {
    const group = { ...groupFor(group_id), title: noteTitle(title), updated_at: new Date().toISOString() };
    groups.set(group.id, group);
    return changed(emit, 'group.rename', group);
  });
  register('notes.group.delete', ({ group_id }, emit) => {
    groupFor(group_id);
    for (const note of groupNotes(group_id)) notes.delete(note.id);
    groups.delete(group_id);
    return changed(emit, 'group.delete', true);
  });
  register('notes.meeting_group', async ({ meeting_id }, emit) => {
    await currentMeeting();
    return changed(emit, 'meeting_group', meetingGroup(meeting_id));
  });
  register('notes.create', ({ group_id, title = '新笔记', content = '' }, emit) =>
    changed(emit, 'create', createNote(groupFor(group_id), title, content)));
  register('notes.update', ({ note_id, title, content }, emit) => {
    const updated = { ...noteFor(note_id), title: noteTitle(title), content, updated_at: new Date().toISOString() };
    notes.set(note_id, updated);
    groups.set(updated.group_id, { ...groupFor(updated.group_id), updated_at: updated.updated_at });
    return changed(emit, 'update', updated);
  });
  register('notes.delete', ({ note_id }, emit) => {
    noteFor(note_id);
    notes.delete(note_id);
    return changed(emit, 'delete', true);
  });
  register('notes.from_chat', async ({ meeting_id, request_id }, emit) => {
    await currentMeeting();
    if (source.projectSummaryEvents) {
      const meeting = await source.meeting(meeting_id);
      if (meeting) meetingTitles.set(meeting_id, meeting.metadata.title);
    }
    if (!meetingTitles.has(meeting_id)) throw new Error('来源会议不存在');
    const messages = (await source.chat(meeting_id)).filter(message => message.request_id === request_id);
    const existingGroup = [...groups.values()].find(group => group.meeting_id === meeting_id);
    const existing = existingGroup && groupNotes(existingGroup.id).find(note => note.source_request_id === request_id);
    if (existing) return changed(emit, 'from_chat', existing);
    const answer = messages.find(message => message.role === 'assistant' && message.status === 'completed' && message.text.trim());
    if (!answer) throw new Error('该回答尚未完成或不存在');
    const question = messages.find(message => message.role === 'user');
    const title = Array.from(question?.text.trim().replace(/\s+/g, ' ') ?? '').slice(0, 80).join('') || '会议问答';
    return changed(emit, 'from_chat', createNote(meetingGroup(meeting_id), title, answer.text, request_id));
  });
}
