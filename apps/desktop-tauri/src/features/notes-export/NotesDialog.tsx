import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import { Flyout } from '../../ui/Flyout';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { Notebook, notesError, type NoteDraft, type NotebookTarget } from './notebook';

const emptyDraft: NoteDraft = { title: '', content: '' };
const saveHint = '修改在切换笔记或关闭时保存';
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

export function NotesDialog({ target, onClose }: { target: NotebookTarget; onClose: () => void }) {
  const [notebook] = useState(() => new Notebook());
  const [draft, setDraft] = useState(emptyDraft);
  const [groupTitle, setGroupTitle] = useState('');
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const operation = useRef(true);
  const loading = useRef<Promise<void> | null>(null);

  useEffect(() => {
    let cancelled = false;
    loading.current ??= notebook.load(target);
    void loading.current.catch(error => {
      if (!cancelled) setError(notesError(error));
    }).finally(() => {
      if (cancelled) return;
      setDraft(notebook.note ?? emptyDraft);
      setGroupTitle(notebook.group?.title ?? '');
      operation.current = false;
      setBusy(false);
    });
    return () => { cancelled = true; };
  }, [notebook, target]);

  async function execute(action: () => Promise<void>, closing = false) {
    if (operation.current) return;
    operation.current = true;
    setBusy(true);
    setError('');
    const previousGroup = notebook.group;
    const previousNote = notebook.note;
    try {
      await action();
      if (closing) { onClose(); return; }
      setDraft(notebook.note ?? emptyDraft);
      setGroupTitle(notebook.group?.title ?? '');
      setSaved(true);
    } catch (error) {
      // Preserve input when saving fails. Reflect any write that succeeded before a later read failed.
      if (notebook.note !== previousNote) setDraft(notebook.note ?? emptyDraft);
      if (notebook.group !== previousGroup) setGroupTitle(notebook.group?.title ?? '');
      setError(notesError(error));
    } finally {
      operation.current = false;
      setBusy(false);
    }
  }

  const save = () => notebook.save(draft);
  const close = () => void execute(save, true);
  const saveThen = (action: () => Promise<void>) => void execute(async () => { await save(); await action(); });
  const noGroup = busy || !notebook.group;
  const noNote = busy || !notebook.note;

  return <Modal title="笔记" className="ft-notes-dialog" onClose={close}
    footer={<button type="button" className="ui-button" disabled={busy} onClick={close}>关闭</button>}>
    <div className="ft-notes-dialog-body" aria-busy={busy}>
      <div className="ft-notes-dialog-columns">
        <div className="ft-notes-dialog-groups">
          <label>笔记分组
            <select className="ui-select" value={notebook.group?.id ?? ''} disabled={busy || !notebook.groups.length}
              onChange={event => {
                const id = event.currentTarget.value;
                void execute(() => notebook.switchGroup(id, draft));
              }}>
              {!notebook.group && <option value="" disabled>选择分组</option>}
              {notebook.groups.map(group => <option key={group.id} value={group.id}>{group.title}</option>)}
            </select>
          </label>
          <input className="ui-input" aria-label="分组名称" placeholder="分组名称" value={groupTitle}
            disabled={noGroup} onChange={event => setGroupTitle(event.currentTarget.value)} />
          <div className="ft-notes-dialog-actions">
            <IconButton label="新建分组" glyph="" disabled={busy} onClick={() => saveThen(() => notebook.createGroup())} />
            <IconButton label="保存分组名称" glyph="" disabled={noGroup}
              onClick={() => saveThen(() => notebook.renameGroup(groupTitle))} />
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
                  if (notebook.note?.id !== note.id) void execute(() => notebook.selectNote(note.id, draft));
                }}><span>{note.title}</span></button>
            </li>)}
          </ul>
        </div>
        <div className="ft-notes-dialog-editor">
          <input className="ui-input" aria-label="笔记标题" placeholder="笔记标题" value={draft.title}
            disabled={noNote} onChange={event => setDraft({ ...draft, title: event.currentTarget.value })} />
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
            value={draft.content} disabled={noNote} onChange={event => setDraft({ ...draft, content: event.currentTarget.value })} />}
        </div>
      </div>
      <p className="ft-notes-save-hint" role="status">{saved ? '已保存 · ' : ''}{saveHint}</p>
      {error && <InfoBar>{error}</InfoBar>}
    </div>
  </Modal>;
}
