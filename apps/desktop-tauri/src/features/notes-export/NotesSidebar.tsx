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
  const [refresh, setRefresh] = useState(0);
  const disabled = !connected || busy;
  const selectedGroup = tree.find(({ group, notes }) =>
    group.id === selected?.groupId && (!selected.noteId || notes.some(note => note.id === selected.noteId)));

  useEffect(() => {
    if (!connected) return;
    let revision = 0;
    let disposed = false;
    async function refreshNotes() {
      const current = ++revision;
      try {
        const next = await loadNotesTree();
        if (!disposed && current === revision) { setTree(next); setError(''); }
      } catch (error) {
        if (!disposed && current === revision) setError(notesError(error));
      }
    }
    const unsubscribe = subscribeEvent('notes.changed', () => void refreshNotes());
    const unsubscribeConfiguration = subscribeEvent('configuration', () => void refreshNotes());
    void refreshNotes();
    return () => { disposed = true; unsubscribe(); unsubscribeConfiguration(); };
  }, [connected, refresh]);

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
    </ul> : <p>暂无笔记，点击 + 新建</p>}
    {editor && <NotesDialog target={editor} reconnect={reconnect} onClose={() => {
      setEditor(null);
      setRefresh(value => value + 1);
    }} />}
  </section>;
}
