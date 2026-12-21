import { useCallback, useEffect, useRef, useState } from 'react';
import { backend_call, clipboard_write, open_directory, reveal_file } from '../../protocol/client';
import type { Configuration, MeetingData, MeetingItem } from '../../protocol/types';
import { notify, run } from '../../state/actions';
import { Flyout } from '../../ui/Flyout';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';

export interface SummaryScheduleProps { configuration: Configuration; connected: boolean; busy: boolean }

export function SummarySchedule({ configuration, connected, busy }: SummaryScheduleProps) {
  const automatic = configuration.automatic_summary ?? true;
  const minutes = configuration.interval_minutes ?? 5;
  const label = automatic ? `自动总结 · 每 ${minutes} 分钟` : '自动总结 · 已关闭';
  return <Flyout className="ft-notes-schedule" label={label} disabled={busy} trigger={<>
    <i className="ui-glyph" aria-hidden="true"></i>{label}<i className="ui-glyph" aria-hidden="true"></i>
  </>}>
    {() => <ScheduleFields automatic={automatic} minutes={minutes} disabled={!connected || busy} />}
  </Flyout>;
}

function ScheduleFields({ automatic, minutes, disabled }: { automatic: boolean; minutes: number; disabled: boolean }) {
  const [draft, setDraft] = useState<string | null>(null);
  const editor = useRef<HTMLDivElement>(null);
  const pendingMinutes = useRef<string | null>(null);

  const save = useCallback((nextAutomatic: boolean) => {
    if (disabled) return;
    const input = pendingMinutes.current;
    const value = input ? Number(input) : minutes;
    const nextMinutes = Number.isFinite(value) ? Math.min(120, Math.max(1, Math.round(value))) : minutes;
    pendingMinutes.current = null;
    setDraft(null);
    if (nextMinutes === minutes && nextAutomatic === automatic) return;
    return run(() => backend_call('schedule.set', { minutes: nextMinutes, automatic: nextAutomatic }));
  }, [automatic, disabled, minutes]);

  useEffect(() => {
    // The shared flyout can unmount on pointerdown before the number input blurs.
    const commitOutside = (event: PointerEvent) => {
      if (pendingMinutes.current !== null && !editor.current?.contains(event.target as Node)) void save(automatic);
    };
    document.addEventListener('pointerdown', commitOutside, true);
    return () => document.removeEventListener('pointerdown', commitOutside, true);
  }, [automatic, save]);

  return <div ref={editor} className="ft-notes-schedule-fields" onBlur={event => {
    if (pendingMinutes.current !== null && !event.currentTarget.contains(event.relatedTarget)) void save(automatic);
  }}>
    <strong>自动总结</strong>
    <label><input type="checkbox" checked={automatic} disabled={disabled}
      onChange={event => void save(event.currentTarget.checked)} />启用</label>
    <label>间隔（分钟）
      <input className="ui-input" type="number" min={1} max={120} step={1}
        value={draft ?? minutes} disabled={disabled} onChange={event => {
          pendingMinutes.current = event.currentTarget.value;
          setDraft(pendingMinutes.current);
        }}
        onKeyDown={event => {
          if (event.key === 'Enter') { event.preventDefault(); void save(automatic); }
        }} />
    </label>
    <p>只总结新增内容；总结失败不影响转写。</p>
  </div>;
}

export interface MeetingActionProps { meeting: MeetingData | null; connected: boolean; busy: boolean }

const copied = {
  all: '已复制会议全部内容',
  transcript: '已复制全部转写',
  summaries: '已复制全部总结',
};

export async function copyMeetingContent(kind: keyof typeof copied, meeting_id: string, io = {
  content: (kind: keyof typeof copied) => backend_call('meetings.content', { kind, meeting_id }),
  write: clipboard_write,
  notify,
}) {
  const { text } = await io.content(kind);
  if (!text.trim()) return;
  await io.write({ text });
  io.notify(copied[kind]);
}

export function MeetingToolbarActions({ meeting, connected, busy }: MeetingActionProps) {
  const directory = meeting?.directory;
  const recording = meeting?.recording_path;
  const hasContent = meeting && (meeting.entries.length > 0 || meeting.summaries.length > 0);
  return <>
    <IconButton className="ft-notes-tool" label="复制会议全部内容" glyph=""
      disabled={!connected || busy || !hasContent} onClick={() => run(() => copyMeetingContent('all', meeting!.metadata.id))} />
    <IconButton className="ft-notes-tool" label="打开记录目录" glyph=""
      disabled={!directory} onClick={() => directory && run(() => open_directory({ path: directory }))} />
    {recording && <IconButton className="ft-notes-tool" label="在文件夹中显示录音" glyph=""
      onClick={() => run(() => reveal_file({ path: recording }))} />}
  </>;
}

export interface HistoryMeetingActionsProps {
  item: MeetingItem; current: boolean; connected: boolean; locked: boolean;
  closeMenu: () => void; openMeeting: () => Promise<boolean>;
}

export async function copyHistoryMeeting(current: boolean, openMeeting: () => Promise<boolean>,
  copy: () => Promise<void>) {
  if (current || await openMeeting()) await copy();
}

export function HistoryMeetingActions({ item, current, connected, locked, closeMenu, openMeeting }: HistoryMeetingActionsProps) {
  return <>
    <button type="button" className="ui-button" onClick={() => {
      closeMenu();
      return run(() => open_directory({ path: item.directory }));
    }}><i className="ui-glyph" aria-hidden="true"></i>打开记录目录</button>
    <button type="button" className="ui-button" disabled={!connected || (!current && locked)} onClick={() => {
      closeMenu();
      return run(() => copyHistoryMeeting(current, openMeeting, () => copyMeetingContent('all', item.id ?? '')));
    }}><i className="ui-glyph" aria-hidden="true"></i>复制全部内容</button>
  </>;
}

export function TranscriptActions({ meeting, connected, busy }: MeetingActionProps) {
  return <IconButton className="ft-notes-card-icon" label="复制全部转写" glyph=""
    disabled={!connected || busy || !meeting?.entries.length} onClick={() => run(() => copyMeetingContent('transcript', meeting!.metadata.id))} />;
}

export interface SummaryActionsProps extends MeetingActionProps { summaryBusy: boolean; onSummaryState: (text: string) => void }

export async function requestSummary(onSummaryState: SummaryActionsProps['onSummaryState'],
  request = () => backend_call('summary.request')) {
  if (await request() === false) onSummaryState('暂无未总结的新内容');
}

export function SummaryActions({ meeting, connected, busy, summaryBusy, onSummaryState }: SummaryActionsProps) {
  return <>
    <button type="button" className="ui-button ft-notes-summary-action" aria-label="立即总结"
      title="立即总结尚未总结的新内容" disabled={!connected || busy || summaryBusy || !meeting?.entries.length}
      onClick={() => run(() => requestSummary(onSummaryState, () => backend_call('summary.request', { meeting_id: meeting?.metadata.id })))}>
      <i className="ui-glyph" aria-hidden="true">{summaryBusy ? '' : ''}</i>{summaryBusy ? '总结中…' : '立即总结'}
    </button>
    <IconButton className="ft-notes-card-icon" label="复制全部总结" glyph=""
      disabled={!connected || busy || !meeting?.summaries.length} onClick={() => run(() => copyMeetingContent('summaries', meeting!.metadata.id))} />
  </>;
}

export interface ExportWarningProps { meetingId?: string; error: string; connected: boolean; busy: boolean }
export function ExportWarning({ meetingId, error, connected, busy }: ExportWarningProps) {
  return error ? <InfoBar severity="warning" action={
    <button type="button" className="ui-button" disabled={!connected || busy} aria-label="重试导出文件"
      onClick={() => run(() => backend_call('meetings.export', { meeting_id: meetingId }))}>重试导出</button>
  }>{error}</InfoBar> : null;
}
