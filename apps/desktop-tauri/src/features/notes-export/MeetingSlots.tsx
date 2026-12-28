import { useCallback, useEffect, useRef, useState } from 'react';
import { backend_call, clipboard_write, export_text, open_directory, reveal_file } from '../../protocol/client';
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
    <i className="ui-glyph" aria-hidden="true"></i><span className="schedule-name">自动总结 · </span>{automatic ? `每 ${minutes} 分钟` : '已关闭'}<i className="ui-glyph" aria-hidden="true"></i>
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
    <p>每次仅总结新增发言。总结失败不影响转写。</p>
  </div>;
}

export interface MeetingActionProps { meeting: MeetingData | null; connected: boolean; busy: boolean }

const copied = {
  all: '已复制会议全部内容',
  transcript: '已复制全部转写',
  summaries: '已复制全部总结',
};

const exported = {
  all: '已导出会议全部内容',
  transcript: '已导出全部转写',
  summaries: '已导出全部总结',
};

const exportSuffix = {
  all: '',
  transcript: '-转写',
  summaries: '-总结',
};

export function meetingExportTitle(title: string | undefined, kind: keyof typeof exported) {
  return (title?.trim() || '会议记录') + exportSuffix[kind];
}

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

export async function exportMeetingContent(
  kind: keyof typeof exported,
  meeting_id: string,
  title?: string,
  io = {
    content: (kind: keyof typeof exported) => backend_call('meetings.content', { kind, meeting_id }),
    save: export_text,
    notify,
  },
) {
  const { text } = await io.content(kind);
  if (!text.trim()) return false;
  const saved = await io.save({ title: meetingExportTitle(title, kind), text, format: 'md' });
  if (saved) io.notify(exported[kind]);
  return saved;
}

export function MeetingToolbarActions({ meeting, connected, busy }: MeetingActionProps) {
  const directory = meeting?.directory;
  const recording = meeting?.recording_path;
  const hasEntries = Boolean(meeting?.entries.length);
  const hasSummaries = Boolean(meeting?.summaries.length);
  const hasContent = hasEntries || hasSummaries;
  const meetingId = meeting?.metadata.id;
  const meetingTitle = meeting?.metadata.title;
  return <>
    <button type="button" className="ui-button ft-notes-tool ft-notes-copy-all" title="复制会议全部内容"
      disabled={!connected || busy || !hasContent} onClick={() => run(() => copyMeetingContent('all', meetingId!))}>
      <i className="ui-glyph" aria-hidden="true">&#xE8C8;</i><span>复制全部</span>
    </button>
    <Flyout className="ft-notes-export" label="导出会议内容" disabled={!connected || busy || !hasContent}
      trigger={<><i className="ui-glyph" aria-hidden="true">&#xE792;</i><span>导出</span><i className="ui-glyph" aria-hidden="true">&#xE70D;</i></>}>
      {close => <div className="ft-notes-export-menu" role="menu" aria-label="导出内容">
        <button type="button" role="menuitem" className="ui-button" disabled={!hasContent} onClick={() => {
          close();
          return run(() => exportMeetingContent('all', meetingId!, meetingTitle));
        }}>全部内容</button>
        <button type="button" role="menuitem" className="ui-button" disabled={!hasEntries} onClick={() => {
          close();
          return run(() => exportMeetingContent('transcript', meetingId!, meetingTitle));
        }}>会议转写</button>
        <button type="button" role="menuitem" className="ui-button" disabled={!hasSummaries} onClick={() => {
          close();
          return run(() => exportMeetingContent('summaries', meetingId!, meetingTitle));
        }}>AI 总结</button>
      </div>}
    </Flyout>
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
  if (await request() === false) onSummaryState('暂无新增发言');
}

export function SummaryActions({ meeting, connected, busy, summaryBusy, onSummaryState }: SummaryActionsProps) {
  return <>
    <button type="button" className="ui-button ft-notes-summary-action" aria-label="立即总结"
      title="总结新增发言" disabled={!connected || busy || summaryBusy || !meeting?.entries.length}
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
