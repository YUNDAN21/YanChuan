import { useEffect, useState } from 'react';
import { subscribeEvent } from '../../state/events';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { loadNotesTree, notesError, type NotebookTarget } from './notebook';
import { NotesDialog } from './NotesDialog';

export interface NotesSidebarProps { meetingId: string | null; connected: boolean; busy: boolean; reconnect?: () => Promise<void> }

export function NotesSidebar({ meetingId, connected, busy, reconnect }: NotesSidebarProps) {
  const [tree, setTree] = useState<Awaited<ReturnType<typeof loadNotesTree>>>([]);
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  const [selected, setSelected] = useState<{ groupId: string; noteId?: string } | null>(null);
  const [editor, setEditor] = useState<NotebookTarget | null>(null);
  const [error, setError] = useState('');
  const disabled = !connected || busy;
  const selectedGroup = tree.find(({ group, notes }) =>
    group.id === selected?.groupId && (!selected.noteId || notes.some(note => note.id === selected.noteId)));

  useEffect(() => {
    if (!connected) return;
    let disposed = false;
    let queued = false;
    let running = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function refreshNotes() {
      if (disposed || running) return;
      running = true;
      queued = false;
      try {
        const next = await loadNotesTree();
        if (!disposed && !queued) { setTree(next); setError(''); }
      } catch (error) {
        if (!disposed && !queued) setError(notesError(error));
      } finally {
        running = false;
        if (queued && !disposed) schedule();
      }
    }
    function schedule() {
      queued = true;
      if (running || disposed) return;
      clearTimeout(timer);
      timer = setTimeout(() => void refreshNotes(), 60);
    }
    const unsubscribe = subscribeEvent('notes.changed', schedule);
    void refreshNotes();
    return () => { disposed = true; clearTimeout(timer); unsubscribe(); };
  }, [connected]);

  function toggleGroup(groupId: string) {
    setSelected({ groupId });
    setCollapsed(previous => {
      const next = new Set(previous);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }

  return <section className="ft-notes-sidebar" aria-label="笔记">
    <header>
      <span>笔记</span>
      <IconButton label="新建笔记" glyph="" disabled={disabled}
        onClick={() => setEditor({ meetingId, groupId: selectedGroup?.group.id, createNote: true })} />
      <IconButton label="整理笔记分组" glyph="" disabled={disabled} onClick={() => setEditor({ meetingId })} />
    </header>
    {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    {tree.length ? <ul className="ft-notes-tree" aria-label="笔记分组列表">
      {tree.map(({ group, notes }) => {
        const expanded = !collapsed.has(group.id);
        return <li key={group.id}>
          <button type="button" className="ui-button ft-notes-tree-row" title={group.title}
            aria-expanded={expanded} aria-current={selectedGroup?.group.id === group.id && !selected?.noteId}
            disabled={!connected} onClick={() => toggleGroup(group.id)}>
            <i className="ui-glyph" aria-hidden="true">{expanded ? '' : ''}</i><span>{group.title}</span>
          </button>
          {expanded && notes.length > 0 && <ul>{notes.map(note => <li key={note.id}>
            <button type="button" className="ui-button ft-notes-tree-row" title={note.title}
              disabled={disabled} aria-current={selected?.noteId === note.id}
              onClick={() => {
                const item = { groupId: group.id, noteId: note.id };
                setSelected(item);
                setEditor({ meetingId, ...item });
              }}><span>{note.title}</span></button>
          </li>)}</ul>}
        </li>;
      })}
    </ul> : !error && <p>暂无笔记，点击「+」新建</p>}
    {editor && <NotesDialog target={editor} reconnect={reconnect} onClose={() => {
      setEditor(null);
    }} />}
  </section>;
}
