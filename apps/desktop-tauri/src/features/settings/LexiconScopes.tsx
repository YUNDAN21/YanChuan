import { useRef, useState } from 'react';
import { lexicon_export, type LexiconBook } from '../../protocol/client';
import { InfoBar } from '../../ui/InfoBar';
import { readTermsFile } from './lexicon';
import { bookSize, checkName, exportBook, restoreBook } from './lexiconBook';
import { errorMessage } from './settingsOperations';

type Props = {
  draft: LexiconBook; locked: boolean; onChange: (book: LexiconBook, name: string | null, message: string) => void;
};

export function GroupForm({ draft, locked, name, onChange }: Props & { name: string | null }) {
  const [value, setValue] = useState(name ?? '');
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState('');

  function rename() {
    try {
      const next = value.trim();
      checkName(draft, next, name ?? undefined);
      const groups = name ? draft.groups.map(g => g.name === name ? { ...g, name: next } : g) :
        [...draft.groups, { name: next, entries: [] }];
      const active_group = name && draft.active_group === name ? next : draft.active_group;
      onChange({ ...draft, groups, active_group }, next, name ? '已改名，保存后生效。' : '已新建专题。如需使用，请在「识别时使用」中选择。');
    } catch (reason) { setError(errorMessage(reason)); }
  }
  function remove() {
    const groups = draft.groups.filter(g => g.name !== name);
    const active_group = draft.active_group === name ? null : draft.active_group;
    onChange({ ...draft, groups, active_group }, null, '已从草稿移除专题。保存后生效。');
  }
  if (confirm) return <>
    <p className="ft-settings-help">将从草稿移除「{name}」及其 {draft.groups.find(g => g.name === name)?.entries.length} 条词条。
      {draft.active_group === name && '保存后将只用通用词库。'}此前的转写不会改变。</p>
    <div className="ft-settings-inline">
      <button className="ui-button" disabled={locked} onClick={() => setConfirm(false)}>保留专题</button>
      <button className="ui-button" disabled={locked} onClick={remove}>确认删除专题</button>
    </div>
  </>;
  return <>
    <label className="ft-settings-field">{name ? '修改专题名称' : '新建专题'}
      <input autoFocus className="ui-input" aria-label="专题名称" autoComplete="off" spellCheck={false} value={value}
        disabled={locked} placeholder="例如，产品例会" onChange={e => { setError(''); setValue(e.currentTarget.value); }}
        onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing) rename(); }} />
    </label>
    <p className="ft-settings-help">可以按项目或会议主题整理词条。每次识别都使用通用词库，还可叠加一个专题。</p>
    <div className="ft-settings-inline">
      <button className="ui-button accent" disabled={locked || !value.trim()} onClick={rename}>{name ? '确认改名' : '创建专题'}</button>
      {name && <button className="ui-button" disabled={locked} onClick={() => setConfirm(true)}>删除专题…</button>}
    </div>
    {error && <InfoBar>{error}</InfoBar>}
  </>;
}

export function BackupForm({ draft, locked, onChange, setBusy }: Props & { setBusy: (busy: boolean) => void }) {
  const file = useRef<HTMLInputElement>(null);
  const [candidate, setCandidate] = useState<LexiconBook>();
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');

  async function transfer(input?: HTMLInputElement) {
    if (locked) return;
    const selected = input?.files?.[0];
    if (input) {
      input.value = '';
      if (!selected) return;
    }
    setBusy(true);
    setError('');
    setMessage('');
    setCandidate(undefined);
    try {
      if (selected) {
        setCandidate(restoreBook(await readTermsFile(selected), draft.revision));
      } else if (await lexicon_export(exportBook(draft), 'json')) {
        setMessage('已导出完整词库备份。');
      }
    } catch (reason) { setError(errorMessage(reason)); }
    finally { setBusy(false); }
  }
  return <>
    <strong>备份或恢复整个词库</strong>
    <p className="ft-settings-help">JSON 备份包含通用词库、所有专题、场景词、当前选择和开关。TXT 和 TSV 只含本组词条。文件是 UTF-8 明文，请妥善保管。要追加部分词条，请返回词库选择「导入文件」。</p>
    <div className="ft-settings-inline">
      <button className="ui-button" disabled={locked} onClick={() => void transfer()}>备份为 JSON</button>
      <button className="ui-button" disabled={locked} onClick={() => file.current?.click()}>选择 JSON 备份…</button>
      <input hidden ref={file} type="file" accept=".json" onChange={event => void transfer(event.currentTarget)} />
    </div>
    {candidate && <>
      <InfoBar severity="warning">载入备份将覆盖当前草稿，保存后生效。当前有 {bookSize(draft)} 条，备份有 {bookSize(candidate)} 条、
        {candidate.groups.length} 个专题、{candidate.cues?.length ?? 0} 个场景词。备份中的词库{candidate.universal.enabled ? '已启用' : '已关闭'}，
        {candidate.active_group ? '已选择「' + candidate.active_group + '」' : '仅使用通用词库'}。</InfoBar>
      <div className="ft-settings-inline">
        <button className="ui-button" disabled={locked} onClick={() => setCandidate(undefined)}>保留当前草稿</button>
        <button className="ui-button accent" disabled={locked}
          onClick={() => onChange(candidate, candidate.active_group, '备份已载入，请确认后保存。')}>载入备份</button>
      </div>
    </>}
    {error && <InfoBar>{error}</InfoBar>}
    {message && <small role="status">{message}</small>}
  </>;
}
