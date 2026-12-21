import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { registerExitSave } from '../../state/exit';
import { Flyout } from '../../ui/Flyout';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { Notebook, notesError, type NoteDraft, type NotebookTarget } from './notebook';

const emptyDraft: NoteDraft = { title: '', content: '' };
const saveHint = '修改在切换笔记、关闭或退出时保存';
const Markdown = lazy(() => import('../../Markdown').then(module => ({ default: module.Markdown })));

function DeleteAction({ label, warning, disabled, confirm }: {
  label: string; warning: string; disabled: boolean; confirm: () => void;
}) {
  return <Flyout label={label} disabled={disabled} className="ft-notes-delete"
    trigger={<i className="ui-glyph" aria-hidden="true"></i>}>
    {close => <>
      <p>{warning}</p>
      <button type="button" className="ui-button" onClick={() => { close(); confirm(); }}>确认删除</button>
    </>}
  </Flyout>;
}

export function NotesDialog({ target, onClose, reconnect }: { target: NotebookTarget; onClose: () => void; reconnect?: () => Promise<void> }) {
  const [notebook] = useState(() => new Notebook());
  const [draft, setDraft] = useState(emptyDraft);
  const [groupTitle, setGroupTitle] = useState('');
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const latest = useRef({ draft: emptyDraft, groupTitle: '' });
  const operation = useRef<Promise<void> | null>(null);
  const loading = useRef<Promise<void> | null>(null);

  function displayCurrent() {
    const value = { draft: notebook.note ?? emptyDraft, groupTitle: notebook.group?.title ?? '' };
    latest.current = value;
    setDraft(value.draft);
    setGroupTitle(value.groupTitle);
  }

  function edit(change: Partial<typeof latest.current>) {
    latest.current = { ...latest.current, ...change };
    setDraft(latest.current.draft);
    setGroupTitle(latest.current.groupTitle);
    setSaved(false);
  }

  useEffect(() => {
    let cancelled = false;
    loading.current ??= notebook.load(target);
    // An exit during an initial read must wait for the editor to adopt the
    // loaded values, not submit its empty initial draft.
    operation.current = loading.current.finally(() => {
      if (cancelled) return;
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
    if (notebook.group && value.groupTitle !== notebook.group.title) {
      await notebook.renameGroup(value.groupTitle);
    }
    if (latest.current !== value) throw new Error('保存期间笔记有新修改，请再次保存。');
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

  async function execute(action: () => Promise<void>, closing = false) {
    if (operation.current) return;
    const submitted = latest.current;
    const previousId = notebook.note?.id;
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
      operation.current = null;
      setBusy(false);
    }
  }

  const close = () => void execute(save, true);
  const saveThen = (action: () => Promise<void>) => void execute(async () => { await save(); await action(); });
  const noGroup = busy || !notebook.group;
  const noNote = busy || !notebook.note;

  return <Modal title="笔记" className="ft-notes-dialog" onClose={close}
    footer={<>
      {reconnect && <button type="button" className="ui-button" disabled={busy}
        onClick={() => void reconnect().catch(error => setError(notesError(error)))}>重新连接后端</button>}
      <button type="button" className="ui-button" disabled={busy} onClick={close}>关闭</button>
    </>}>
    <div className="ft-notes-dialog-body" aria-busy={busy}>
      <div className="ft-notes-dialog-columns">
        <div className="ft-notes-dialog-groups">
          <label>笔记分组
            <select className="ui-select" value={notebook.group?.id ?? ''} disabled={busy || !notebook.groups.length}
              onChange={event => {
                const id = event.currentTarget.value;
                saveThen(() => notebook.switchGroup(id));
              }}>
              {!notebook.group && <option value="" disabled>选择分组</option>}
              {notebook.groups.map(group => <option key={group.id} value={group.id}>{group.title}</option>)}
            </select>
          </label>
          <input className="ui-input" aria-label="分组名称" placeholder="分组名称" value={groupTitle}
            disabled={noGroup} onChange={event => edit({ groupTitle: event.currentTarget.value })} />
          <div className="ft-notes-dialog-actions">
            <IconButton label="新建分组" glyph="" disabled={busy} onClick={() => saveThen(() => notebook.createGroup())} />
            <IconButton label="保存分组名称" glyph="" disabled={noGroup}
              onClick={() => void execute(save)} />
            <DeleteAction label="删除分组" warning="删除当前分组及其中全部笔记？会议原文和问答仍会保留。"
              disabled={noGroup} confirm={() => void execute(() => notebook.deleteGroup())} />
          </div>
          <div className="ft-notes-dialog-actions">
            <IconButton label="新建笔记" glyph="" disabled={busy} onClick={() => saveThen(() => notebook.createNote())} />
            <DeleteAction label="删除笔记" warning="删除当前笔记？此操作无法撤销。"
              disabled={noNote} confirm={() => void execute(() => notebook.deleteNote())} />
          </div>
          <ul className="ft-notes-dialog-list" aria-label="笔记列表">
            {notebook.notes.map(note => <li key={note.id}>
              <button type="button" className="ui-button ft-notes-tree-row" title={note.title}
                aria-current={notebook.note?.id === note.id} disabled={busy} onClick={() => {
                  if (notebook.note?.id !== note.id) saveThen(() => notebook.selectNote(note.id));
                }}><span>{note.title}</span></button>
            </li>)}
          </ul>
        </div>
        <div className="ft-notes-dialog-editor">
          <input className="ui-input" aria-label="笔记标题" placeholder="笔记标题" value={draft.title}
            disabled={noNote} onChange={event => edit({ draft: { ...latest.current.draft, title: event.currentTarget.value } })} />
          <div className="ft-notes-dialog-actions">
            <button type="button" role="switch" aria-label="预览" aria-checked={preview}
              className="ui-button ft-notes-preview-toggle" disabled={busy}
              onClick={() => setPreview(!preview)}>{preview ? '预览' : '编辑'}</button>
            <IconButton label="保存笔记" glyph="" disabled={noNote} onClick={() => void execute(save)} />
          </div>
          {preview ? <div className="ft-notes-preview">
            <Suspense fallback={<p className="ft-notes-save-hint">正在显示内容…</p>}>
              <Markdown text={draft.content} onError={error => setError(notesError(error))} />
            </Suspense>
          </div> : <textarea className="ui-textarea" aria-label="笔记正文" placeholder="写下想法，支持 Markdown…"
            value={draft.content} disabled={noNote} onChange={event => edit({ draft: { ...latest.current.draft, content: event.currentTarget.value } })} />}
        </div>
      </div>
      <p className="ft-notes-save-hint" role="status">{saved ? '已保存 · ' : ''}{saveHint}</p>
      {error && <InfoBar>{error}</InfoBar>}
    </div>
  </Modal>;
}
