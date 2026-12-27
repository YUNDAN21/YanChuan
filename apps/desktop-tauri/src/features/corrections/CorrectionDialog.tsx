import { useEffect, useRef, useState, type RefObject } from 'react';
import { backend_call, type LexiconBook } from '../../protocol/client';
import type { MeetingData, TextReview } from '../../protocol/types';
import { time } from '../../model';
import { notify } from '../../state/actions';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { cleanBook, groupEntries, withEntries } from '../settings/lexiconBook';
import { errorMessage } from '../settings/settingsOperations';
import { targetFor, useTranscriptSelection, fieldOffset, storedOffset, firstPassSelection, type TextTarget } from './selection';
import { SegmentTools } from './SegmentEditor';
import type { PlayerControl } from '../playback/RecordingPlayer';
import './corrections.css';

export function SelectionAction({ pane, meeting, disabled, open }: {
  pane: RefObject<HTMLDivElement | null>; meeting: MeetingData; disabled: boolean; open: (target: TextTarget) => void;
}) {
  const picked = useTranscriptSelection(pane, meeting.metadata.id);
  const item = picked && meeting.entries.find(entry => entry.id === picked.id && entry.text === picked.text);
  if (!picked || !item) return <small className="correction-hint">{picked === null ? '请在同一段内选词' :
    meeting.edits ? '选中文字可更正' : '选词可加入词库'}</small>;
  return <button type="button" className="ui-button correction-action" disabled={disabled}
    onMouseDown={e => e.preventDefault()} onClick={() => open(targetFor(meeting, item, picked.start, picked.end))}>
    {meeting.edits ? '更正或加词' : '加入词库'}
  </button>;
}

type Mode = 'edit' | 'add' | 'both';

export function CorrectionDialog({ target, meeting, connected, close, player }: {
  player?: RefObject<PlayerControl | null>;
  target: TextTarget; meeting: MeetingData; connected: boolean; close: () => void;
}) {
  const { meetingId, entry, revision } = target;
  const editable = !!meeting.edits;
  const [cursor, setCursor] = useState(target.start);
  const [range, setRange] = useState([target.start, target.end]);
  const [start, end] = range;
  const selected = entry.text.slice(start, end);
  const [mode, setMode] = useState<Mode>(editable ? 'edit' : 'add');
  const [replacement, setReplacement] = useState('');
  const [alias, setAlias] = useState('');
  const [review, setReview] = useState<TextReview>();
  const [reviewError, setReviewError] = useState('');
  const [reviewAttempt, setReviewAttempt] = useState(0);
  const [book, setBook] = useState<LexiconBook>();
  const [group, setGroup] = useState<string | null>(null);
  const [bookError, setBookError] = useState('');
  const [reload, setReload] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [committed, setCommitted] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  const feedback = useRef<HTMLDivElement>(null);
  const adds = mode !== 'edit';
  const changes = mode !== 'add' && !committed;
  const current = meeting.entries.find(row => row.id === entry.id);
  const stale = !committed && (!current || current.text !== entry.text ||
    (meeting.edits?.[entry.id]?.revision ?? 0) !== revision ||
    (review && (review.entry_id !== entry.id || review.current !== entry.text || review.state.revision !== revision)));
  const locked = busy || !connected || !!stale || meeting.metadata.id !== meetingId;
  const standard = replacement.trim() || (mode === 'add' ? selected.trim() : '');
  const groupRemoved = group !== null && !!book && !book.groups.some(g => g.name === group);
  const canApply = !locked && (!changes || (review && standard !== selected)) && !!standard &&
    !!selected.trim() && (!adds || (!!book && !groupRemoved));
  const canUndo = review?.state.can_undo && !committed;
  const first = mode === 'edit' && !committed && !review?.state.changed
    ? firstPassSelection(entry.text, review?.unprompted, start, end) : undefined;
  const suggested = mode === 'edit' && !committed && !review?.state.changed
    ? firstPassSelection(entry.text, review?.suggestion, start, end) : undefined;
  const retryBook = () => { setBook(undefined); setBookError(''); setReload(n => n + 1); };

  useEffect(() => {
    field.current?.setSelectionRange(fieldOffset(target.entry.text, target.start), fieldOffset(target.entry.text, target.end));
  }, [target]);
  useEffect(() => {
    if (error) feedback.current?.scrollIntoView({ block: 'nearest' });
  }, [error]);
  useEffect(() => {
    setReview(undefined);
    if (!editable || !connected || committed) return;
    let active = true;
    setReviewError('');
    void backend_call('transcript.review', { meeting_id: meetingId, entry_id: entry.id })
      .then(data => { if (active) setReview(data); })
      .catch(reason => { if (active) setReviewError(errorMessage(reason)); });
    return () => { active = false; };
  }, [connected, meetingId, entry.id, editable, committed, reviewAttempt]);
  useEffect(() => {
    if (!adds || !connected || book) return;
    let active = true;
    void backend_call('lexicon.book').then(value => {
      if (!active) return;
      setBook(value);
      if (!reload) setGroup(value.active_group);
      setBookError('');
    }).catch(reason => { if (active) setBookError(errorMessage(reason)); });
    return () => { active = false; };
  }, [adds, connected, book, reload]);

  function choose(next: Mode) {
    setMode(next);
    setAlias(next === 'both' ? selected.trim() : '');
    setError('');
  }

  function select(from: number, to: number) {
    setCursor(from);
    if (committed || busy || from === to || (from === start && to === end)) return;
    setRange([from, to]);
    setReplacement('');
    setAlias(mode === 'both' ? entry.text.slice(from, to).trim() : '');
    setError('');
  }

  useEffect(() => {
    const node = field.current;
    if (!node) return;
    const read = () => select(storedOffset(entry.text, node.selectionStart), storedOffset(entry.text, node.selectionEnd));
    // React's synthetic select event can miss native read-only textarea
    // selection changes (including keyboard and accessibility commands).
    node.addEventListener('select', read);
    node.addEventListener('pointerup', read);
    node.addEventListener('keyup', read);
    return () => {
      node.removeEventListener('select', read);
      node.removeEventListener('pointerup', read);
      node.removeEventListener('keyup', read);
    };
  });

  async function save(undo = false) {
    if (locked || (undo ? !canUndo : !canApply)) return;
    setBusy(true);
    setError('');
    let edited = committed;
    try {
      const next = adds && !undo && book
        ? cleanBook(withEntries(book, group, [...groupEntries(book, group), {standard, alias: alias.trim()}]))
        : undefined;
      if (changes || undo) {
        await backend_call('transcript.edit', {
          meeting_id: meetingId, edit: { entry_id: entry.id, revision,
            action: undo ? { kind: 'undo' } : {
              kind: 'replace', start_utf16: start, end_utf16: end, expected: selected, replacement: standard,
            } },
        });
        edited = true;
        setCommitted(true);
      }
      if (next) {
        await backend_call('lexicon.saveBook', { book: next });
      }
      notify(undo ? '已撤销上一次更正' : mode === 'edit' ? '已更正这一处' :
        mode === 'add' ? '已加入词库' : '已更正并加入词库');
      close();
    } catch (reason) {
      setError((edited ? '正文已更正，词条未保存。' : '') + errorMessage(reason));
      if (adds && (edited || !changes)) retryBook();
    } finally { setBusy(false); }
  }

  return <Modal title={editable ? '修改转写' : '加入词库'} className="correction-dialog" busy={busy}
    onClose={() => { if (!busy) close(); }} footer={<>
      {canUndo && <button className="ui-button undo-edit" disabled={locked} onClick={() => void save(true)}>撤销上次更正</button>}
      <button className="ui-button accent" disabled={!canApply} onClick={() => void save()}>
        {committed ? '重试加入词库' : mode === 'edit' ? '更正这一处' : mode === 'add' ? '加入词库' : '更正并加入词库'}
      </button>
      <button className="ui-button" disabled={busy} onClick={close}>{committed ? '关闭' : '取消'}</button>
    </>}>
    <div className="correction-body">
      <label className="correction-field">
        <span>{time(entry.start_seconds)}　{committed ? '更正前的正文' : '请选择要修改的文字'}</span>
        <textarea ref={field} className="ui-textarea" readOnly rows={3} aria-label="本段正文" value={entry.text} />
      </label>
      {editable && !committed && meeting.metadata.status === 'ended' && (!meeting.metadata.file_progress || meeting.metadata.file_progress.eof) &&
        <SegmentTools meeting={meeting} target={target} cursor={cursor} player={player} locked={locked} close={close} />}
      {review?.suggestion && !committed && <div className="correction-original">
        <p>建议核对　{review.suggestion}</p>
        {suggested && <button className="ui-button" disabled={locked} onClick={() => {
          setReplacement(suggested); setError('');
        }}>填入建议写法</button>}
        <button className="ui-button" disabled={busy} onClick={close}>保留原文</button>
      </div>}
      {review && (review.unprompted || review.original !== entry.text || review.automatic !== entry.text) &&
        <details className="correction-original">
          <summary>{review.unprompted ? '对比使用词库提示前后的结果' : '对比自动纠错前后的结果'}</summary>
          {review.unprompted && <p>初次识别　{review.unprompted}</p>}
          <p>{review.unprompted ? '使用提示后' : '模型原文'}　{review.original}</p>
          {!review.suggestion && review.automatic !== review.unprompted && review.automatic !== review.original && <p>自动纠错后　{review.automatic}</p>}
          {first && <button className="ui-button" disabled={locked} onClick={() => {
            setReplacement(first); setError('');
          }}>填入初次识别结果</button>}
        </details>}
      {editable && !committed ? <div className="correction-modes" role="group" aria-label="操作">
        {([['edit', '仅改这一处'], ['add', '仅加词'], ['both', '更正并加词']] as const).map(([id, label]) =>
          <button key={id} className="ui-button" aria-pressed={mode === id} disabled={busy}
            onClick={() => choose(id)}>{label}</button>)}
      </div> : !editable && <p>旧会议只支持加词，原转写保持不变。</p>}
      {selected.trim() ? <div className="correction-selection">已选　<mark>{selected}</mark></div> :
        <p role="status">请先在上方正文中选择一处文字。</p>}
      <label className="correction-field">{mode === 'edit' ? '更正为' : '标准词'}
        <input className="ui-input" autoComplete="off" spellCheck={false} value={replacement}
          aria-label="更正或标准词" placeholder={mode === 'add' ? selected.trim() || '选中文字作为标准词' : '输入正确写法'}
          disabled={busy} onChange={e => { setReplacement(e.currentTarget.value); setError(''); }} />
      </label>
      {adds && <>
        <div className="correction-pair">
          <label className="correction-field">易错写法（选填）
            <input className="ui-input" autoComplete="off" spellCheck={false} value={alias} disabled={busy}
              aria-label="易错写法" placeholder="留空只添加标准词" onChange={e => { setAlias(e.currentTarget.value); setError(''); }} />
          </label>
          <label className="correction-field">加入词库
            <select className="ui-select" aria-label="加入词库位置" value={group ?? ''} disabled={busy || !book}
              onChange={e => { setGroup(e.currentTarget.value || null); setError(''); }}>
              {groupRemoved && <option disabled value={group ?? ''}>原专题已删除，请重新选择</option>}
              <option value="">通用词库</option>
              {book?.groups.map(g => <option key={g.name} value={g.name}>{g.name}</option>)}
            </select>
          </label>
        </div>
        {groupRemoved && <InfoBar severity="warning">原专题已删除，请选择词条的保存位置。</InfoBar>}
        {book && !groupRemoved && <p>{!book.universal.enabled ? '词库尚未启用，请到设置中开启。' :
          group && group !== book.active_group ? '此专题尚未选用，请到设置中切换。' :
            !book.universal.hints && !alias.trim() ? '识别提示已关闭，单独的标准词暂不生效。' :
            book.cues?.length ? '仅对后续包含场景词的片段生效。' :
            '保存后从下一段开始生效。'}</p>}
        {bookError && <InfoBar action={<button className="ui-button" disabled={busy} onClick={retryBook}>重试</button>}>{bookError}</InfoBar>}
      </>}
      {changes && <p>只修改选中的文字，已有总结和问答保持不变。</p>}
      {committed && <p>转写已保存，后续修改仅影响词库。</p>}
      {reviewError && connected && !committed && <InfoBar action={
        <button type="button" className="ui-button" disabled={busy}
          onClick={() => setReviewAttempt(n => n + 1)}>重新核对</button>
      }>{reviewError}</InfoBar>}
      {!connected && <InfoBar severity="warning">本地服务已断开，请重新连接。</InfoBar>}
      {stale && <InfoBar severity="warning">正文已更新，请关闭后重新选择。</InfoBar>}
      {error && <div ref={feedback}><InfoBar>{error}</InfoBar></div>}
    </div>
  </Modal>;
}
