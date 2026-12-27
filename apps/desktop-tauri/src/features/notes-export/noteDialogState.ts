import type { NoteEntry, NoteGroup } from '../../protocol/types';
import type { NoteDraft } from './notebook';

export function isNoteDirty(
  note: Pick<NoteEntry, 'title' | 'content'> | null,
  group: Pick<NoteGroup, 'title'> | null,
  draft: NoteDraft,
  groupTitle: string,
): boolean {
  const noteChanged = note ? draft.title !== note.title || draft.content !== note.content : false;
  const groupChanged = group ? groupTitle !== group.title : false;
  return noteChanged || groupChanged;
}

export function isSaveShortcut(event: {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
}): boolean {
  return (event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 's';
}

export function deleteGroupWarning(groupTitle?: string): string {
  const title = groupTitle?.trim();
  return title
    ? `删除分组「${title}」及其中全部笔记？会议原文和问答仍会保留。`
    : '删除当前分组及其中全部笔记？会议原文和问答仍会保留。';
}

export function deleteNoteWarning(noteTitle?: string): string {
  const title = noteTitle?.trim();
  return title
    ? `删除笔记「${title}」？此操作无法撤销。`
    : '删除当前笔记？此操作无法撤销。';
}

export function noteMarkdownDocument(draft: NoteDraft): string {
  const title = draft.title.trim();
  const content = draft.content;
  if (!title) return content;
  const trimmed = content.trimStart();
  if (/^#\s/.test(trimmed)) return content;
  return trimmed ? `# ${title}\n\n${content}` : `# ${title}\n`;
}
