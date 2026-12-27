import type { MeetingData, VoiceLibrary } from '../../protocol/types';
import type { SpeakerChoice } from './speakers';

export type VoiceBadgeState = 'ready' | 'warning' | 'error' | 'muted';

export interface VoiceBadge {
  text: string;
  state: VoiceBadgeState;
}

export function voiceModelBadge(
  data: Pick<VoiceLibrary, 'runtime_ready' | 'full' | 'ready'>,
): VoiceBadge {
  if (data.runtime_ready === false) return { text: '缺少识别组件', state: 'error' };
  if (data.full) return { text: '模型已就绪', state: 'ready' };
  if (data.ready) return { text: '仅支持实时识别', state: 'warning' };
  return { text: '缺少模型', state: 'warning' };
}

export function voiceLibraryBadge(
  library?: Pick<VoiceLibrary, 'enabled' | 'runtime_ready' | 'ready'>,
  loadError?: string,
): VoiceBadge {
  if (!library) return loadError ? { text: '无法读取声纹库', state: 'error' } : { text: '读取中…', state: 'muted' };
  if (!library.enabled) return { text: '声纹识别已关闭', state: 'muted' };
  if (library.runtime_ready === false) return { text: '缺少声纹识别组件', state: 'error' };
  if (!library.ready) return { text: '缺少模型', state: 'warning' };
  return { text: '声纹识别已开启', state: 'ready' };
}

export function extendSpeakerPalette(
  base: ReadonlyMap<string, number>,
  extraNames: readonly string[],
): Map<string, number> {
  const palette = new Map(base);
  for (const name of extraNames) {
    if (name && !palette.has(name)) palette.set(name, palette.size % 6);
  }
  return palette;
}

export function speakerChoiceTone(
  choice: Pick<SpeakerChoice, 'name' | 'group'>,
  palette: ReadonlyMap<string, number>,
): number {
  if (choice.name) {
    const assigned = palette.get(choice.name);
    if (assigned !== undefined) return assigned;
  }
  return (choice.group ?? 0) % 6;
}

export function speakerGroupTone(
  group: number,
  name: string | undefined,
  palette: ReadonlyMap<string, number>,
): number {
  if (name) {
    const assigned = palette.get(name);
    if (assigned !== undefined) return assigned;
  }
  return group % 6;
}

export function hasVoicePanelDraft(options: {
  excludedCount: number;
  removeId: string;
  names: Record<string, string>;
  reviewedNames: ReadonlyMap<number, string>;
  people: readonly { id: string; name: string }[];
}): boolean {
  if (options.excludedCount > 0 || options.removeId !== '') return true;
  for (const [key, value] of Object.entries(options.names)) {
    if (key.startsWith('group:')) {
      const group = Number(key.split(':')[2]);
      if (value !== (options.reviewedNames.get(group) ?? '')) return true;
    } else {
      const person = options.people.find(item => item.id === key);
      if (person ? value !== person.name : value.trim() !== '') return true;
    }
  }
  return false;
}

export function postMeetingAnalyzeBlockReason(
  meeting?: MeetingData | null,
  live = false,
): string | null {
  if (!meeting || live) return null;
  const { status, file_progress } = meeting.metadata;
  const action = meeting.speakers ? '重新识别' : '识别';
  if (file_progress && !file_progress.eof) {
    return `本次导入转写尚未完成，暂时无法${action}发言人。仍可在转写中手动修改发言人姓名。`;
  }
  const hasRecording = Boolean(meeting.recording_path);
  const hasUsableImport = Boolean(file_progress?.eof);
  if (!hasRecording && !hasUsableImport) {
    return `本次会议没有保存原始录音，也没有可用的导入文件，无法${action}发言人。仍可在转写中手动修改发言人姓名。`;
  }
  if (status !== 'ended' && (file_progress || !meeting.entries.length)) {
    return `本次会议尚未正常结束，无法${action}发言人。仍可在转写中手动修改发言人姓名。`;
  }
  return null;
}
