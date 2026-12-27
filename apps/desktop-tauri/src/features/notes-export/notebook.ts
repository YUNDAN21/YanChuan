import { backend_call, clipboard_write, export_text } from '../../protocol/client';
import type { NoteEntry, NoteGroup } from '../../protocol/types';
import { notify } from '../../state/actions';
import { noteMarkdownDocument } from './noteDialogState';

export type NoteDraft = Pick<NoteEntry, 'title' | 'content'>;
export interface NotebookTarget { meetingId: string | null; groupId?: string; noteId?: string; createNote?: boolean }

export async function loadNotesTree(call = backend_call) {
  return call('notes.tree');
}

export class Notebook {
  groups: NoteGroup[] = [];
  notes: NoteEntry[] = [];
  group: NoteGroup | null = null;
  note: NoteEntry | null = null;
  private unconfirmedNote?: string;
  private unconfirmedGroup?: string;

  constructor(private readonly call = backend_call) {}

  async load({ meetingId, groupId, noteId, createNote }: NotebookTarget) {
    if (!groupId && meetingId) {
      const group = await this.call('notes.meeting_group', { meeting_id: meetingId });
      groupId = group.id;
    }
    this.groups = await this.call('notes.groups');
    await this.openGroup(this.groups.find(group => group.id === groupId) ?? this.groups[0]);
    if (noteId) this.note = this.notes.find(note => note.id === noteId) ?? null;
    if (createNote) await this.createNote();
  }

  private async openGroup(group: NoteGroup | undefined) {
    const notes = group ? await this.call('notes.list', { group_id: group.id }) : [];
    this.group = group ?? null;
    this.notes = notes;
    this.note = notes[0] ?? null;
  }

  async switchGroup(groupId: string, draft?: NoteDraft) {
    if (draft) await this.save(draft);
    await this.openGroup(this.groups.find(group => group.id === groupId));
  }

  async selectNote(noteId: string, draft?: NoteDraft) {
    if (draft) await this.save(draft);
    this.note = this.notes.find(note => note.id === noteId) ?? null;
  }

  async save({ title, content }: NoteDraft) {
    if (!this.note || (this.unconfirmedNote !== this.note.id && title === this.note.title && content === this.note.content)) return;
    // A timeout can follow a successful commit. Even a subsequent edit back to
    // the old contents needs an acknowledged write before the editor can close.
    this.unconfirmedNote = this.note.id;
    const saved = await this.call('notes.update', { note_id: this.note.id, title, content });
    this.unconfirmedNote = undefined;
    this.notes = this.notes.map(note => note.id === saved.id ? saved : note);
    this.note = saved;
  }

  async createGroup() {
    const group = await this.call('notes.group.create', { title: '新分组' });
    this.groups = [group, ...this.groups];
    this.group = group;
    this.notes = [];
    this.note = null;
  }

  async renameGroup(title: string) {
    if (!this.group) return;
    if (title === this.group.title && this.unconfirmedGroup !== this.group.id) return;
    this.unconfirmedGroup = this.group.id;
    const group = await this.call('notes.group.rename', { group_id: this.group.id, title });
    this.unconfirmedGroup = undefined;
    this.groups = [group, ...this.groups.filter(item => item.id !== group.id)];
    this.group = group;
  }

  async deleteGroup() {
    if (!this.group) return;
    const groupId = this.group.id;
    await this.call('notes.group.delete', { group_id: groupId });
    this.groups = this.groups.filter(group => group.id !== groupId);
    this.group = null;
    this.notes = [];
    this.note = null;
    await this.openGroup(this.groups[0]);
  }

  async createNote() {
    if (!this.group) await this.createGroup();
    const note = await this.call('notes.create', { group_id: this.group!.id, title: '新笔记', content: '' });
    this.notes = [note, ...this.notes];
    this.note = note;
  }

  async deleteNote() {
    if (!this.note) return;
    const noteId = this.note.id;
    await this.call('notes.delete', { note_id: noteId });
    this.notes = this.notes.filter(note => note.id !== noteId);
    this.note = this.notes[0] ?? null;
  }
}

export const notesError = (error: unknown) => error instanceof Error ? error.message : String(error);

export async function copyNoteContent(
  content: string,
  io = { write: clipboard_write, notify },
) {
  if (!content.trim()) return false;
  await io.write({ text: content });
  io.notify('已复制笔记正文');
  return true;
}

export async function exportNoteMarkdown(
  draft: NoteDraft,
  io = { save: export_text, notify },
) {
  const text = noteMarkdownDocument(draft);
  if (!text.trim()) return false;
  const saved = await io.save({
    title: draft.title.trim() || '笔记',
    text,
    format: 'md',
  });
  if (saved) io.notify('已导出 Markdown');
  return saved;
}
