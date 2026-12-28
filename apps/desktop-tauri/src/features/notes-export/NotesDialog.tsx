import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { registerExitSave } from '../../state/exit';
import { Flyout } from '../../ui/Flyout';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { copyNoteContent, exportNoteMarkdown, Notebook, notesError, type NoteDraft, type NotebookTarget } from './notebook';
import { deleteGroupWarning, deleteNoteWarning, isNoteDirty, isSaveShortcut } from './noteDialogState';

const emptyDraft: NoteDraft = { title: '', content: '' };
const saveHint = '按 Ctrl+S 立即保存，切换笔记、关闭窗口或退出时也会自动保存';
const Markdown = lazy(() => import('../../Markdown').then(module => ({ default: module.Markdown })));

function DeleteAction({ label, confirmLabel, warning, disabled, confirm }: {
  label: string; confirmLabel: string; warning: string; disabled: boolean; confirm: () => void;
}) {
  return <Flyout label={label} disabled={disabled} className="ft-notes-delete"
    trigger={<i className="ui-glyph" aria-hidden="true">&#xE74D;</i>}>
    {close => <>
      <p>{warning}</p>
      <button type="button" className="ui-button danger" onClick={() => { close(); confirm(); }}>{confirmLabel}</button>
    </>}
  </Flyout>;
}

export function NotesDialog({ target, onClose, reconnect }: { target: NotebookTarget; onClose: () => void; reconnect?: () => Promise<void> }) {
  const [notebook] = useState(() => new Notebook());
  const [draft, setDraft] = useState(emptyDraft);
  const [groupTitle, setGroupTitle] = useState('');
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(true);
  const [transferring, setTransferring] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  const latest = useRef({ draft: emptyDraft, groupTitle: '' });
  const operation = useRef<Promise<void> | null>(null);
  const loading = useRef<Promise<void> | null>(null);
  const initialized = useRef(false);
  const switching = useRef(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);

  function displayCurrent() {
    const value = { draft: notebook.note ?? emptyDraft, groupTitle: notebook.group?.title ?? '' };
    latest.current = value;
    setDraft(value.draft);
    setGroupTitle(value.groupTitle);
  }

  function edit(change: Partial<typeof latest.current>) {
    if (switching.current) return;
    latest.current = { ...latest.current, ...change };
    setDraft(latest.current.draft);
    setGroupTitle(latest.current.groupTitle);
    setSaved(false);
  }

  useEffect(() => {
    if (initialized.current) return;
    let cancelled = false;
    loading.current ??= notebook.load(target);
    // An exit during an initial read must wait for the editor to adopt the
    // loaded values, not submit its empty initial draft.
    operation.current = loading.current.finally(() => {
      if (cancelled) return;
      initialized.current = true;
      displayCurrent();
      operation.current = null;
      setBusy(false);
    });
    void operation.current.catch(error => {
      if (!cancelled) setError(notesError(error));
    });
    return () => { cancelled = true; };
  }, [notebook, target]);

  async function save() {
    const value = latest.current;
    await notebook.save(value.draft);
    await notebook.renameGroup(value.groupTitle);
    if (latest.current !== value) throw new Error('笔记有新的修改，请再次保存。');
  }

  useLayoutEffect(() => registerExitSave(async () => {
    try {
      if (operation.current) await operation.current;
      setBusy(true);
      operation.current = save();
      await operation.current;
      displayCurrent();
      setSaved(true);
    } catch (error) {
      setError(notesError(error));
      throw error;
    } finally {
      operation.current = null;
      setBusy(false);
    }
  }), [notebook]);

  async function execute(action: () => Promise<void>, options: { closing?: boolean; mutatesSelection?: boolean } = {}) {
    const { closing = false, mutatesSelection = false } = options;
    if (operation.current) return;
    const submitted = latest.current;
    const previousId = notebook.note?.id;
    const active = !closing && !mutatesSelection && document.activeElement instanceof HTMLElement &&
      body.current?.contains(document.activeElement) ? document.activeElement : null;
    const selection = active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement
      ? { start: active.selectionStart, end: active.selectionEnd } : null;
    switching.current = closing || mutatesSelection;
    setBusy(true);
    setError('');
    try {
      operation.current = action();
      await operation.current;
      if (latest.current !== submitted) return;
      if (closing) { onClose(); return; }
      displayCurrent();
      setSaved(true);
    } catch (error) {
      if (latest.current === submitted && notebook.note?.id !== previousId) displayCurrent();
      setError(notesError(error));
    } finally {
      switching.current = false;
      operation.current = null;
      setBusy(false);
      if (active && active.isConnected) {
        requestAnimationFrame(() => {
          if (!active.isConnected || active.matches(':disabled')) return;
          active.focus();
          if (selection && (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) &&
            selection.start !== null && selection.end !== null) {
            try { active.setSelectionRange(selection.start, selection.end); } catch {}
          }
        });
      }
    }
  }

  const close = () => void execute(save, { closing: true });
  const saveThen = (action: () => Promise<void>, after?: () => void) => void execute(async () => {
    await save();
    await action();
    after?.();
  }, { mutatesSelection: true });

  async function runTransfer(task: () => Promise<unknown>) {
    if (busy || transferring) return;
    setTransferring(true);
    setError('');
    try {
      await task();
    } catch (err) {
      if (mounted.current) setError(notesError(err));
    } finally {
      if (mounted.current) setTransferring(false);
    }
  }

  const saveShortcut = useRef<() => void>(() => {});
  saveShortcut.current = () => {
    if (!busy && (notebook.note || notebook.group)) void execute(save);
  };
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isSaveShortcut(event)) return;
      event.preventDefault();
      event.stopPropagation();
      saveShortcut.current();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const noGroup = busy || !notebook.group;
  const noNote = busy || !notebook.note;
  const dirty = isNoteDirty(notebook.note, notebook.group, draft, groupTitle);

  return <Modal title="笔记" className="ft-notes-dialog" busy={busy} backdropClose={false} onClose={close}
    footer={<>
      {reconnect && <button type="button" className="ui-button" disabled={busy}
        onClick={() => void reconnect().catch(error => setError(notesError(error)))}>重新连接</button>}
      <button type="button" className="ui-button" data-modal-close disabled={busy} onClick={close}>关闭</button>
    </>}>
    <div ref={body} className="ft-notes-dialog-body" aria-busy={busy}>
      <div className="ft-notes-dialog-columns">
        <div className="ft-notes-dialog-groups">
          <section className="ft-notes-section" aria-label="分组">
            <div className="ft-notes-section-head">
              <span className="ft-notes-section-title">分组</span>
              <div className="ft-notes-dialog-actions">
                <IconButton label="新建分组" glyph="&#xE710;" disabled={busy} onClick={() => saveThen(() => notebook.createGroup())} />
                <DeleteAction label="删除分组" confirmLabel="确认删除分组"
                  warning={deleteGroupWarning(notebook.group?.title)}
                  disabled={noGroup} confirm={() => void execute(() => notebook.deleteGroup(), { mutatesSelection: true })} />
              </div>
            </div>
            <select className="ui-select" aria-label="笔记分组" value={notebook.group?.id ?? ''} disabled={busy || !notebook.groups.length}
              onChange={event => {
                const id = event.currentTarget.value;
                saveThen(() => notebook.switchGroup(id));
              }}>
              {!notebook.group && <option value="" disabled>选择分组</option>}
              {notebook.groups.map(group => <option key={group.id} value={group.id}>{group.title}</option>)}
            </select>
            <div className="ft-notes-group-rename">
              <input className="ui-input" aria-label="分组名称" placeholder="分组名称" value={groupTitle}
                disabled={noGroup} onChange={event => edit({ groupTitle: event.currentTarget.value })} />
              <IconButton label="保存分组名称" glyph="&#xE74E;" disabled={noGroup} onClick={() => void execute(save)} />
            </div>
          </section>
          <section className="ft-notes-section ft-notes-section-notes" aria-label="笔记">
            <div className="ft-notes-section-head">
              <span className="ft-notes-section-title">笔记</span>
              <div className="ft-notes-dialog-actions">
                <IconButton label="新建笔记" glyph="&#xE710;" disabled={busy}
                  onClick={() => saveThen(() => notebook.createNote(), () => setPreview(false))} />
                <DeleteAction label="删除笔记" confirmLabel="确认删除笔记"
                  warning={deleteNoteWarning(notebook.note?.title)}
                  disabled={noNote} confirm={() => void execute(async () => {
                    await notebook.renameGroup(latest.current.groupTitle);
                    await notebook.deleteNote();
                  }, { mutatesSelection: true })} />
              </div>
            </div>
            <ul className="ft-notes-dialog-list" aria-label="笔记列表">
              {notebook.notes.map(note => <li key={note.id}>
                <button type="button" className="ui-button ft-notes-tree-row" title={note.title}
                  aria-current={notebook.note?.id === note.id} disabled={busy} onClick={() => {
                    if (notebook.note?.id !== note.id) saveThen(() => notebook.selectNote(note.id));
                  }}><span>{note.title}</span></button>
              </li>)}
            </ul>
          </section>
        </div>
        <div className="ft-notes-dialog-editor">
          <input className="ui-input" aria-label="笔记标题" placeholder="笔记标题" value={draft.title}
            disabled={noNote} onChange={event => edit({ draft: { ...latest.current.draft, title: event.currentTarget.value } })} />
          <div className="ft-notes-editor-bar">
            <div className="ft-notes-segmented" role="group" aria-label="编辑或预览">
              <button type="button" className="ui-button" aria-pressed={!preview} disabled={busy}
                onClick={() => setPreview(false)}>编辑</button>
              <button type="button" className="ui-button" aria-pressed={preview} disabled={busy}
                onClick={() => setPreview(true)}>预览</button>
            </div>
            <div className="ft-notes-editor-actions">
              <button type="button" className="ui-button ft-notes-action-btn"
                disabled={noNote || transferring || !draft.content.trim()}
                title="复制笔记正文" onClick={() => void runTransfer(() => copyNoteContent(latest.current.draft.content))}>
                <i className="ui-glyph" aria-hidden="true">&#xE8C8;</i>复制正文
              </button>
              <button type="button" className="ui-button ft-notes-action-btn"
                disabled={noNote || transferring || (!draft.content.trim() && !draft.title.trim())}
                title="另存为 Markdown 文件" onClick={() => void runTransfer(() => exportNoteMarkdown(latest.current.draft))}>
                <i className="ui-glyph" aria-hidden="true">&#xE792;</i>导出 Markdown
              </button>
              <button type="button" className="ui-button ft-notes-save-btn" disabled={noNote && noGroup}
                title="保存笔记（Ctrl+S）" onClick={() => void execute(save)}>
                <i className="ui-glyph" aria-hidden="true">&#xE74E;</i>保存
              </button>
            </div>
          </div>
          {preview ? <div className="ft-notes-preview">
            <Suspense fallback={<p className="ft-notes-save-hint">正在显示内容…</p>}>
              <Markdown text={draft.content} onError={error => setError(notesError(error))} />
            </Suspense>
          </div> : <textarea className="ui-textarea" aria-label="笔记正文" placeholder="写下想法，支持 Markdown…"
            value={draft.content} disabled={noNote} onChange={event => edit({ draft: { ...latest.current.draft, content: event.currentTarget.value } })} />}
        </div>
      </div>
      <p className="ft-notes-save-hint" role="status">{dirty ? '有未保存修改 · ' : saved ? '已保存 · ' : ''}{saveHint}</p>
      {error && <InfoBar>{error}</InfoBar>}
    </div>
  </Modal>;
}
