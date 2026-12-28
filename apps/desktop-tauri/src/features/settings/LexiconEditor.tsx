import { useEffect, useRef, useState } from 'react';
import { time } from '../../model';
import { backend_call, lexicon_export, type Lexicon, type LexiconBook, type Term, type TextCorrection } from '../../protocol/client';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { checkTerms, parseTerms, readTermsFile, serializeTerms } from './lexicon';
import { bookSize, cleanBook, groupEntries, promptUsage, withEntries } from './lexiconBook';
import {
  clampLexiconPage,
  filterLexiconEntries,
  paginateLexiconEntries,
  shiftPinnedOnDelete,
  shiftPinnedOnInsert,
} from './lexiconFilter';
import { BackupForm, GroupForm } from './LexiconScopes';
import { errorMessage } from './settingsOperations';

const pageSize = 8;

function Review({ meetingId }: { meetingId?: string }) {
  const [entries, setEntries] = useState<TextCorrection[]>();
  const [error, setError] = useState('');
  useEffect(() => {
    let current = true;
    void backend_call('lexicon.review', { meeting_id: meetingId }).then(rows => {
      if (current) setEntries(rows);
    }).catch(reason => { if (current) setError(errorMessage(reason)); });
    return () => { current = false; };
  }, [meetingId]);
  if (error) return <InfoBar>{error}</InfoBar>;
  return <div className="ft-lexicon-review">
    <p className="ft-settings-help">{meetingId ? '当前会议' : '本次字幕'}的纠错记录。场景词触发重新识别后，可对比两次结果。未设置场景词时，初次识别可能已使用词库提示。</p>
    {!entries ? <p role="status">正在读取…</p> : !entries.length ? <p>暂无变化记录。</p> :
      entries.map((item, index) => <article key={index}>
        <strong>{time(item.start_seconds)}</strong>
        {item.suggestion && <p>建议核对　{item.suggestion}</p>}
        {item.unprompted && <p>初次识别　{item.unprompted}</p>}
        <p>{item.unprompted ? '使用提示后' : '模型原文'}　{item.original}</p>
        {!item.suggestion && item.original !== item.text && <p>自动纠错后　{item.text}</p>}
      </article>)}
  </div>;
}

export function LexiconEditor({ connected, meetingId, onClose }: {
  connected: boolean; meetingId?: string; onClose: () => void;
}) {
  const [cuesText,setCuesText] = useState('');
  const [book, setBook] = useState<LexiconBook>();
  const [selected, setSelected] = useState<string | null>(null);
  const [view, setView] = useState<'terms' | 'import' | 'review' | 'create' | 'manage' | 'backup'>('terms');
  const [batch, setBatch] = useState('');
  const [query, setQuery] = useState('');
  const [pinned, setPinned] = useState<Set<number>>(() => new Set());
  const [page, setPage] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [status, setStatus] = useState('');
  const file = useRef<HTMLInputElement>(null);
  const feedback = useRef<HTMLDivElement>(null);
  useEffect(() => { if (error) feedback.current?.scrollIntoView({ block: 'nearest' }); }, [error]);
  const focusNew = useRef(false);
  const firstStandard = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (!connected || book) return;
    let current = true;
    void backend_call('lexicon.book').then(value => {
      if (current) {
        setBook(value);
        setCuesText(value.cues?.join("，")??"");
        setSelected(value.active_group);
        setError('');
      }
    }).catch(reason => { if (current) setError(errorMessage(reason)); });
    return () => { current = false; };
  }, [connected, book]);
  useEffect(() => {
    if (focusNew.current) {
      firstStandard.current?.focus();
      focusNew.current = false;
    }
  }, [book]);

  const locked = !connected || busy;
  const draft = book?.universal;
  const entries = book ? groupEntries(book, selected) : [];
  const totalSize = book ? bookSize(book) : 0;
  const entriesFull = totalSize >= 1000;
  const groupsFull = (book?.groups.length ?? 0) >= 32;
  const editingScopeStatus = !draft ? ''
    : !draft.enabled ? ' · 词库未启用，暂不生效'
    : selected !== null && selected !== book?.active_group ? ' · 当前专题未在「识别时使用」中选中，暂不参与识别'
    : ' · 当前已启用';
  const filtering = query.trim().length > 0;
  const filtered = filterLexiconEntries(entries, query, filtering ? pinned : undefined);
  const { page: currentPage, pages, items: visible } = paginateLexiconEntries(filtered, page, pageSize);
  const usage = book ? promptUsage(book) : { words: 0, bytes: 0, over: false };
  const reset = () => { setError(''); setStatus(''); };
  function changeQuery(next: string) {
    setQuery(next);
    setPinned(new Set());
    setPage(0);
  }
  function switchView(next: typeof view) {
    reset();
    if (next !== 'terms') setPinned(new Set());
    setView(next);
  }
  function update({ entries: list, ...patch }: Partial<Lexicon>) {
    reset();
    setBook(value => {
      if (!value) return value;
      const next = { ...value, universal: { ...value.universal, ...patch } };
      return list ? withEntries(next, selected, list) : next;
    });
  }
  function choose(name: string | null) {
    reset();
    setSelected(name);
    setQuery('');
    setPinned(new Set());
    setPage(0);
    setBatch('');
  }
  function changeBook(value: LexiconBook, name: string | null, message: string) {
    setBook(value);
    setCuesText(value.cues?.join("，")??"");
    choose(name);
    setView('terms');
    setStatus(message);
  }
  function replace(index: number, patch: Partial<Term>) {
    if (filtering) {
      setPinned(current => {
        if (current.has(index)) return current;
        const next = new Set(current);
        next.add(index);
        return next;
      });
    }
    update({ entries: entries.map((entry, i) => i === index ? { ...entry, ...patch } : entry) });
  }
  function clean(list = entries) {
    const result = list.map(row => ({ standard: row.standard.trim(), alias: row.alias.trim() }));
    checkTerms(result);
    return result;
  }
  function append() {
    try {
      const imported = parseTerms(batch);
      const next = clean([...entries, ...imported]);
      if (book) cleanBook(withEntries(book, selected, next), false);
      setQuery('');
      setPinned(new Set());
      setPage(Math.floor(entries.length / pageSize));
      update({ entries: next });
      setBatch('');
      switchView('terms');
      setStatus('已追加 ' + imported.length + ' 条，保存后生效。');
    } catch (reason) { setError(errorMessage(reason)); }
  }
  async function readFile(input: HTMLInputElement) {
    const selected = input.files?.[0];
    input.value = '';
    if (!selected) return;
    setBusy(true);
    reset();
    try {
      const text = await readTermsFile(selected);
      setBatch(current => current ? current + '\n' + text : text);
      setStatus('已读入 ' + text.split(/\r\n?|\n/).filter(row => row.trim()).length + ' 行，请核对后追加。');
    } catch (reason) { setError(errorMessage(reason)); }
    finally { setBusy(false); }
  }
  async function apply(action: 'save' | 'txt' | 'tsv') {
    if (locked || !book) return;
    setBusy(true);
    reset();
    try {
      const terms = clean();
      if (action === 'save') {
        await backend_call('lexicon.saveBook', { book: cleanBook(book) });
        onClose();
      } else if (await lexicon_export(serializeTerms(terms, action), action)) {
        setStatus('已导出 ' + terms.length + ' 条。');
      }
    } catch (reason) { setError(errorMessage(reason)); }
    finally { setBusy(false); }
  }
  const close = () => { if (!busy) onClose(); };
  return <Modal title="自定义词库" className="ft-lexicon" busy={busy} backdropClose={false} onClose={close} footer={<>
    {view === 'terms' ? <>
      <button type="button" className="ui-button accent" disabled={locked || !draft || (draft.hints && usage.over)}
        onClick={() => void apply('save')}>保存</button>
      <button type="button" className="ui-button" data-modal-close disabled={busy} onClick={close}>取消</button>
    </> : <>
      {view === 'import' && <button type="button" className="ui-button accent" disabled={locked || !batch.trim()} onClick={append}>追加到词库</button>}
      <button type="button" className="ui-button" disabled={busy} onClick={() => switchView('terms')}>返回词库</button>
    </>}
  </>}>
    <div className="ft-settings-modal-body">
      {!connected && <InfoBar severity="warning">本地服务已断开，草稿尚未保存。</InfoBar>}
      {!draft && !error && connected && <p role="status">正在读取词库…</p>}
      {book && draft && view === 'terms' && <>
        <div className="ft-settings-inline">
          <button className="ui-button ft-settings-switch" role="switch" aria-checked={draft.enabled} disabled={locked}
            onClick={() => update({ enabled: !draft.enabled })}><span aria-hidden="true" />启用词库</button>
          <label><input type="checkbox" checked={draft.hints} disabled={locked}
            onChange={event => update({ hints: event.currentTarget.checked })} />识别时提示标准词</label>
          {draft.hints && <label><input type="checkbox" checked={!!draft.guarded} disabled={locked}
            onChange={event => update({ guarded: event.currentTarget.checked })} />保守提示</label>}
        </div>
        <p className="ft-settings-help">{draft.hints && book.cues?.length
          ? (draft.guarded ? '出现指定的场景词时，使用词库重新识别。点击「查看纠错记录」可对比两次结果。' : '出现指定的场景词时，使用词库重新识别。如果新结果不含场景词，保留初次结果。')
          : draft.hints
          ? (draft.guarded ? '未识别出完整标准词时，会关闭提示重新识别，耗时可能增加。相似词仍可能误改。' : '标准词会提示模型，也可能影响无关语音。')
          : '仅填写标准词的条目暂不生效。'}识别后只按易错写法纠错。两个汉字需独立出现，建议填写完整短语。</p>
        <details className="ft-lexicon-cues">
          <summary>场景词{book.cues?.length ? ' · 已限制使用场景' : ' · 可选'}</summary>
          <label className="ft-settings-field">用逗号分隔，最多 32 个
            <input className="ui-input" aria-label="场景词" autoComplete="off" spellCheck={false}
              placeholder="例如，会议纪要，项目进度" disabled={locked} value={cuesText}
              onChange={event => {
                const text = event.currentTarget.value;
                reset();
                setCuesText(text);
                const cues=text.split(/[,，]/).map(x=>x.trim()).filter(Boolean);
                setBook({ ...book, cues: cues.length ? cues : undefined });
              }} />
          </label>
          <p className="ft-settings-help">仅当初次转写包含任一场景词时，才使用通用词库和所选专题。留空则全程使用。英文区分大小写。场景词识别有误时可能漏词，同音词也可能误改。结果有变化时，本机会保留初次转写。</p>
        </details>
        <div className="ft-lexicon-scopes">
          <label className="ft-settings-field">识别时使用
            <select className="ui-select" aria-label="识别时使用" disabled={locked} value={book.active_group ?? ''}
              onChange={event => {
                const name = event.currentTarget.value || null;
                setBook({ ...book, active_group: name });
                choose(name);
              }}>
              <option value="">只用通用词库</option>
              {book.groups.map(g => <option key={g.name} value={g.name}>通用 + {g.name}</option>)}
            </select>
          </label>
          <label className="ft-settings-field">正在编辑
            <select className="ui-select" aria-label="正在编辑" disabled={locked} value={selected ?? ''}
              onChange={event => choose(event.currentTarget.value || null)}>
              <option value="">通用词库</option>
              {book.groups.map(g => <option key={g.name} value={g.name}>{g.name}</option>)}
            </select>
          </label>
          <div className="ft-settings-inline">
            <button className="ui-button" disabled={locked || groupsFull}
              title={groupsFull ? '最多可建 32 个专题词库，请删除不需要的专题后再新建' : undefined}
              onClick={() => switchView('create')}>新建专题</button>
            {selected && <button className="ui-button" disabled={locked} onClick={() => switchView('manage')}>管理专题…</button>}
          </div>
        </div>
        <div className="ft-settings-inline">
          <button type="button" className="ui-button" disabled={locked || entriesFull}
            title={entriesFull ? '通用和所有专题合计最多 1000 条，请删除部分词条后再添加' : undefined}
            onClick={() => {
            focusNew.current = true;
            setPage(0);
            if (filtering) setPinned(current => shiftPinnedOnInsert(current, 0));
            update({ entries: [{ alias: '', standard: '' }, ...entries] });
          }}>添加词条</button>
          <button type="button" className="ui-button" disabled={locked} onClick={() => switchView('import')}>导入文件…</button>
          <button type="button" className="ui-button" disabled={locked} onClick={() => switchView('backup')}>导出与备份…</button>
          <button type="button" className="ui-button ft-lexicon-audit" disabled={locked} onClick={() => switchView('review')}>查看纠错记录</button>
        </div>
        {entries.length > 0 && <div className="ft-lexicon-search-row">
          <input type="search" className="ui-input ft-lexicon-search" aria-label="搜索词条"
            placeholder="搜索易错写法或标准词" autoComplete="off" spellCheck={false}
            disabled={locked} value={query} onChange={event => changeQuery(event.currentTarget.value)} />
          {query && <button type="button" className="ui-button" disabled={locked} onClick={() => changeQuery('')}>清空</button>}
        </div>}
        <small>{filtering ? `筛选 ${filtered.length} / ${entries.length} 条` : `本组 ${entries.length} 条`} · 共 {totalSize}/1000 条{draft.hints ? ' · 识别提示 ' + usage.words + '/64 个词，' + usage.bytes + '/512 字节' : ' · 仅纠错'}{editingScopeStatus}</small>
        {entriesFull && <InfoBar severity="warning">词库已达 1000 条上限（通用与所有专题合计），请删除部分词条后再添加或导入。</InfoBar>}
        {groupsFull && <InfoBar severity="warning">专题数量已达 32 个上限，请删除不需要的专题后再新建。</InfoBar>}
        {draft.hints && usage.over && <InfoBar severity="warning">提示限 64 个标准词、合计 512 个 UTF-8 字节。请精简词条或关闭识别提示。</InfoBar>}
        {entries.length === 0 ? <div className="ft-lexicon-empty">还没有词条。可添加“言川”，或指定“延川字幕 → 言川字幕”。</div> :
          visible.length === 0 ? <div className="ft-lexicon-empty">
            <span>没有匹配「{query.trim()}」的词条。</span>
            <button type="button" className="ui-button" disabled={locked} onClick={() => changeQuery('')}>清空搜索</button>
          </div> :
          <div className="ft-lexicon-grid">
            <div className="ft-lexicon-row"><span /><span>易错写法（选填）</span><span /><span>标准词</span></div>
            {visible.map(({ index, entry: { alias, standard } }, offset) => {
              return <div key={index} className="ft-lexicon-row">
                <small>{index + 1}</small>
                <input className="ui-input" autoComplete="off" spellCheck={false} value={alias} aria-label={'易错写法 ' + (index + 1)} disabled={locked}
                  placeholder={draft.hints ? "留空只提示" : "留空不纠错"} onChange={event => replace(index, { alias: event.currentTarget.value })} />
                <span aria-hidden="true">→</span>
                <input className="ui-input" autoComplete="off" spellCheck={false} ref={offset === 0 ? firstStandard : undefined} value={standard}
                  aria-label={'标准词 ' + (index + 1)} disabled={locked} placeholder="必填"
                  onChange={event => replace(index, { standard: event.currentTarget.value })} />
                <IconButton glyph="&#xE74D;" label={'删除词条 ' + (index + 1)} disabled={locked} onClick={() => {
                  const remaining = entries.filter((_, i) => i !== index);
                  const nextPinned = filtering ? shiftPinnedOnDelete(pinned, index) : pinned;
                  if (remaining.length === 0) {
                    setQuery('');
                    setPinned(new Set());
                    update({ entries: remaining });
                    setPage(0);
                    return;
                  }
                  if (filtering) setPinned(nextPinned);
                  update({ entries: remaining });
                  const nextFiltered = filterLexiconEntries(remaining, query, filtering ? nextPinned : undefined);
                  setPage(clampLexiconPage(currentPage, nextFiltered.length, pageSize));
                }} />
              </div>;
            })}
          </div>}
        {pages > 1 && <div className="ft-settings-inline">
          <button type="button" className="ui-button" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}>上一页</button>
          <span>{currentPage + 1} / {pages}</span>
          <button type="button" className="ui-button" disabled={currentPage + 1 >= pages} onClick={() => setPage(currentPage + 1)}>下一页</button>
        </div>}
        <p className="ft-settings-help">保存在本机，从下个新片段开始生效。此前转写保持不变。</p>
      </>}
      {book && (view === 'create' || view === 'manage') &&
        <GroupForm draft={book} name={view === 'create' ? null : selected} locked={locked} onChange={changeBook} />}
      {book && view === 'backup' && <>
        <strong>导出「{selected || '通用词库'}」中的 {entries.length} 条词条</strong>
        <div className="ft-settings-inline">
          <button className="ui-button" disabled={locked || !entries.length} onClick={() => void apply('txt')}>导出 TXT</button>
          <button className="ui-button" disabled={locked || !entries.length} onClick={() => void apply('tsv')}>导出 TSV</button>
        </div>
        <BackupForm draft={book} locked={locked} setBusy={setBusy} onChange={changeBook} />
      </>}
      {view === 'import' && <>
        <strong>追加到「{selected || '通用词库'}」</strong>
        <div className="ft-settings-inline">
          <button className="ui-button" disabled={locked} onClick={() => file.current?.click()}>选择 TXT / TSV 文件</button>
          <input hidden ref={file} type="file" accept=".txt,.tsv" onChange={event => void readFile(event.currentTarget)} />
          <span>也可粘贴文本，每行一条</span>
        </div>
        <textarea className="ui-textarea" autoComplete="off" spellCheck={false} aria-label="批量词条" rows={10} disabled={locked} value={batch}
          placeholder={'灵枢\n延川字幕 → 言川字幕'} onChange={event => { setBatch(event.currentTarget.value); reset(); }} />
        <p className="ft-settings-help">请选择不超过 1 MB 的 UTF-8 文本。可只写标准词，或用 →、-&gt;、制表符分隔易错写法和标准词。追加后仍需保存。</p>
      </>}
      {view === 'review' && <Review key={meetingId} meetingId={meetingId} />}
      {status && <small role="status">{status}</small>}
      {error && <div ref={feedback}><InfoBar>{error}</InfoBar></div>}
    </div>
  </Modal>;
}
