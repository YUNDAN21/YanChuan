import type { Configuration, MeetingData, MeetingItem } from '../../protocol/types';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';

export interface SummaryScheduleProps { configuration: Configuration; connected: boolean; busy: boolean }
export function SummarySchedule({ configuration }: SummaryScheduleProps) {
  const label = configuration.automatic_summary ? `自动总结 · 每 ${configuration.interval_minutes ?? 5} 分钟` : '自动总结 · 已关闭';
  return <button className="ui-button ft-notes-schedule" disabled aria-label={label}>
    <i className="ui-glyph" aria-hidden="true"></i>{label}<i className="ui-glyph" aria-hidden="true"></i>
  </button>;
}

export interface MeetingActionProps { meeting: MeetingData | null; connected: boolean; busy: boolean }
export function MeetingToolbarActions({ meeting }: MeetingActionProps) {
  return <>
    <IconButton className="ft-notes-tool" label="复制会议全部内容" glyph="" disabled />
    <IconButton className="ft-notes-tool" label="打开记录目录" glyph="" disabled />
    {meeting?.recording_path && <IconButton className="ft-notes-tool" label="在文件夹中显示录音" glyph="" disabled />}
  </>;
}

export interface HistoryMeetingActionsProps {
  item: MeetingItem; current: boolean; connected: boolean; locked: boolean;
  closeMenu: () => void; openMeeting: () => Promise<boolean>;
}
export function HistoryMeetingActions(_props: HistoryMeetingActionsProps) {
  return <>
    <button className="ui-button" disabled><i className="ui-glyph" aria-hidden="true"></i>打开记录目录</button>
    <button className="ui-button" disabled><i className="ui-glyph" aria-hidden="true"></i>复制全部内容</button>
  </>;
}

export function TranscriptActions(_props: MeetingActionProps) {
  return <IconButton className="ft-notes-card-icon" label="复制全部转写" glyph="" disabled />;
}

export interface SummaryActionsProps extends MeetingActionProps { summaryBusy: boolean; onSummaryState: (text: string) => void }
export function SummaryActions({ summaryBusy }: SummaryActionsProps) {
  return <>
    <button className="ui-button ft-notes-summary-action" disabled><i className="ui-glyph" aria-hidden="true">{summaryBusy ? '' : ''}</i>{summaryBusy ? '总结中…' : '立即总结'}</button>
    <IconButton className="ft-notes-card-icon" label="复制全部总结" glyph="" disabled />
  </>;
}

export interface ExportWarningProps { error: string; connected: boolean; busy: boolean }
export function ExportWarning({ error }: ExportWarningProps) {
  return error ? <InfoBar severity="warning" action={<button className="ui-button" disabled aria-label="重试导出文件">重试导出</button>}>{error}</InfoBar> : null;
}

export interface NotesSidebarProps { meetingId: string | null; connected: boolean; busy: boolean }
export function NotesSidebar(_props: NotesSidebarProps) {
  return <section className="ft-notes-sidebar" aria-label="笔记">
    <header><span>笔记</span><IconButton label="新建笔记" glyph="" disabled /><IconButton label="整理笔记分组" glyph="" disabled /></header>
    <p>暂无笔记，点击 + 新建</p>
  </section>;
}
