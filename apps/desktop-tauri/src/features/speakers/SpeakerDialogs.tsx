import { useEffect, useState } from 'react';
import { time } from '../../model';
import { backend_call } from '../../protocol/client';
import type { SpeakerEdit, Speakers, TranscriptEntry, VoiceLibrary } from '../../protocol/types';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { cleanEdit, effectiveGroup, groupName, roster, speakerGroups, speakerChoices, speakerPalette, speakerStyle, speakerIdentity, reservedSpeakerName, choiceKey, type SpeakerChoice } from './speakers';
import { extendSpeakerPalette, speakerChoiceTone, speakerGroupTone, voiceLibraryBadge } from './speakerDisplay';
import { ReviewGroups } from './ReviewGroups';
import './speakers.css';

const message = (e: unknown) => e instanceof Error ? e.message : String(e);

function Roster({ value, onChange, disabled }: { value: string; onChange: (s: string) => void; disabled?: boolean }) {
  return <label className="speaker-roster">参会人名单（可选）
    <textarea className="ui-textarea" rows={2} data-modal-focus aria-label="参会人名单" disabled={disabled} value={value}
      placeholder="每行一个姓名，也可用顿号或逗号分隔" onChange={event => onChange(event.currentTarget.value)} />
  </label>;
}

export function SpeakerSetup({ participants, previous, apply, close, manage, refresh = true, saveAudio, recordingSettings }: {
  previous?: string[];
  recordingSettings?: () => void;
  refresh?: boolean;
  saveAudio?: boolean;
  manage: () => void;
  participants?: string[]; apply: (names?: string[]) => void; close: () => void;
}) {
  const [library, setLibrary] = useState<VoiceLibrary>();
  const [loadError, setLoadError] = useState('');
  useEffect(() => {
    if (!refresh) return;
    let disposed = false;
    setLoadError('');
    void backend_call('voiceprints.list').then(value => {
      if (!disposed) setLibrary(value);
    }).catch(reason => { if (!disposed) setLoadError(message(reason)); });
    return () => { disposed = true; };
  }, [refresh]);
  const [input, setInput] = useState(participants?.join('、') ?? '');
  const [error, setError] = useState('');
  const currentNames = input.split(/[\r\n,，、]+/).map(n => n.trim().toLowerCase());
  function toggle(name: string) {
    try {
      const names = roster(input);
      const next = currentNames.includes(name.toLowerCase())
        ? names.filter(n => n.toLowerCase() !== name.toLowerCase()) : [...names, name];
      setInput(roster(next.join('、')).join('、'));
      setError('');
    } catch (e) { setError(message(e)); }
  }
  function save() {
    try { apply(roster(input)); }
    catch (reason) { setError(message(reason)); }
  }
  const badge = voiceLibraryBadge(library, loadError);
  return <Modal className="speaker-modal" title="参会人设置" backdropClose={false} onClose={close} footer={<>
    <button type="button" className="ui-button accent" onClick={save}>确定</button>
    <button type="button" className="ui-button" data-modal-close onClick={close}>取消</button>
  </>}>
    <div className="speaker-body">
      <p>名单仅用于下一场会议。留空也会自动区分发言人。</p>
      {saveAudio === false && <InfoBar severity="warning" action={recordingSettings &&
        <button type="button" className="ui-button" onClick={recordingSettings}>录音设置</button>}>
        现场录制不保存原始录音，会后无法回听或重新识别发言人。</InfoBar>}
      <div className="voice-wrap">
        <span className="voice-pill" data-state={badge.state}>{badge.text}</span>
        <button type="button" className="ui-button speaker-manage" onClick={manage}>声纹库与模型</button>
      </div>
      {loadError && <InfoBar>{loadError}</InfoBar>}
      <Roster value={input} onChange={text => { setInput(text); setError(''); }} />
      {!!previous?.length && !input.trim() && <div className="voice-wrap">
        <button type="button" className="ui-button" onClick={() => {
          setInput(previous.join('、')); setError('');
        }}>沿用当前会议名单（{previous.length} 人）</button>
      </div>}
      {!!library?.people.length && <div className="voice-wrap roster-chips">{library.people.map(({name}) =>
        <button key={name} className="ui-button" aria-pressed={currentNames.includes(name.toLowerCase())}
          onClick={() => toggle(name)}>{name}</button>)}</div>}
      <p>{library?.enabled && library.ready
        ? '名单留空时，自动匹配本机声纹库中的所有人。填写后，仅匹配名单内的参会人。'
        : '可按声音分组并手动指定姓名。自动匹配姓名需在「声纹库与模型」中启用声纹识别并配置模型。'}</p>
      {error && <InfoBar>{error}</InfoBar>}
    </div>
  </Modal>;
}

export function SpeakerBindings({ speakers, entries, meetingId, entryId, close, connected, anchor }: {
  anchor?: DOMRect;
  speakers: Speakers; entries: TranscriptEntry[]; meetingId: string; entryId?: number;
  close: () => void; connected: boolean;
}) {
  const [draft, setDraft] = useState<SpeakerEdit>(speakers.settings);
  const [input, setInput] = useState(draft.participants.join('、'));
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const { turns } = speakers;
  const selected = entries.find(entry => entry.id === entryId);
  const voice = selected && speakers.labels?.[selected.id];
  const [quick, setQuick] = useState(entryId !== undefined);
  const [action, setAction] = useState<'choose' | 'create' | 'rename'>('choose');
  const [renameKey, setRenameKey] = useState('');
  const [name, setName] = useState('');
  const reviewed = Object.values(speakers.labels ?? {}).some(label => label.reviewed);
  const groupFor = (id: number) => effectiveGroup(speakers, id, draft);
  // Live speaker events can replace the settings object without a user edit.
  const [initial] = useState(speakers.settings);
  const dirty = input !== initial.participants.join('、') ||
    Object.keys({ ...initial.bindings, ...draft.bindings }).some(key => initial.bindings[+key] !== draft.bindings[+key]);
  const canCorrect = connected && draft.revision === speakers.settings.revision && !saving && !dirty;
  const undoGroupEntry = speakers.undo_group_entry;
  async function correct(
    scope: 'entry' | 'group' | 'undo_group' | 'rename' | 'move' | 'merge',
    id: number | undefined,
    value = '',
    options: { identity?: string; anchor?: number; target_group?: number } = {},
  ) {
    if (id === undefined || !canCorrect) return;
    setSaving(true);
    try {
      await backend_call('speakers.correct', {
        meeting_id: meetingId, revision: speakers.settings.revision,
        entry_id: id, name: value, scope, ...options,
      });
      close();
    } catch (e) { setError(message(e)); } finally { setSaving(false); }
  }
  function moveTo(choice?: SpeakerChoice) {
    if (choice?.name) return correct('entry', selected?.id, choice.name);
    const dest = choice?.anchor !== undefined ? { anchor: choice.anchor } : { target_group: choice?.group };
    return correct('move', selected?.id, '', dest);
  }
  const groups = speakerGroups(turns, draft.overrides);
  const nextManual = Array.from({ length: 32 }, (_, i) => 33 + i).find(id => !groups.includes(id));
  let participants: string[] = [];
  let invalid = '';
  try { participants = roster(input); } catch (e) { invalid = message(e); }
  const stale = draft.revision !== speakers.settings.revision;
  const status = !connected ? '本地服务已断开，请重新连接。' : stale ? '发言人信息已更新，请关闭后重新打开。' : invalid || error;
  const summaries = new Map<number, { count: number; first: TranscriptEntry }>();
  for (const entry of entries) {
    const { group, reviewed: isReview } = groupFor(entry.id);
    if (!group || isReview) continue;
    const summary = summaries.get(group);
    if (summary) summary.count++;
    else summaries.set(group, { count: 1, first: entry });
  }
  const originals = groups.filter(group => !reviewed || summaries.has(group) || draft.bindings[group]);
  function change(group: number, name: string) {
    const bindings = { ...draft.bindings };
    if (name) bindings[group] = name;
    else delete bindings[group];
    setDraft({ ...draft, bindings });
    setError('');
  }
  async function save() {
    if (saving || !connected || stale) return;
    try {
      const settings = cleanEdit(turns, draft, input);
      setSaving(true);
      await backend_call('speakers.update', { meeting_id: meetingId, settings });
      close();
    } catch (e) { setError(message(e)); }
    finally { setSaving(false); }
  }
  const basePalette = speakerPalette(speakers);
  const effectivePalette = extendSpeakerPalette(basePalette, [...participants, ...Object.values(draft.bindings)]);
  const editsGroups = draft.bindings !== initial.bindings;
  const dismiss = () => { if (!saving) close(); };
  if (quick && selected) {
    const active = speakerIdentity(speakers, selected.id);
    const choose = action === 'choose';
    const rename = action === 'rename';
    const choices = speakerChoices(speakers);
    const activeIndex = choices.findIndex(item => choiceKey(item) === active.key);
    if (activeIndex > 0) choices.unshift(...choices.splice(activeIndex, 1));
    const original = (item: SpeakerChoice) => reviewed && !item.name && item.anchor === undefined && choiceKey(item) !== active.key;
    const current = activeIndex >= 0 ? choices[0] : undefined;
    const moved = draft.overrides[selected.id] !== undefined || draft.review_links?.[selected.id] !== undefined;
    const currentLabel = current?.label ?? active.label;
    const legacyName = active.person && !active.alias && reservedSpeakerName(active.person);
    const count = rename ? entries.filter(e => speakerIdentity(speakers, e.id).key === renameKey).length : 0;
    function switchTo(next: typeof action) {
      setName(next === 'rename' && (active.person || active.alias) ? active.label : '');
      setRenameKey(next === 'rename' ? active.key : '');
      setAction(next);
      setError('');
    }
    const submit = () => {
      const value = name.trim();
      if (!value || !canCorrect || (rename && value === active.label)) return;
      if (reservedSpeakerName(value)) {
        setError('这是系统分组名称。请返回列表选择发言人，或填写其他姓名。');
        return;
      }
      if (rename && renameKey !== active.key) {
        setError('本句发言人已更新，请重新选择。');
        return;
      }
      if (!rename && choices.some(item => item.label === value || item.name === value)) {
        setError('本场已有同名发言人，请返回列表选择。');
        return;
      }
      void correct(rename ? 'rename' : 'entry', selected.id, value, rename ? { identity: renameKey } : {});
    };
    return <Modal key={action} className="speaker-modal speaker-quick" title={choose ? "选择发言人" : rename ? "修改发言人姓名" : "新建发言人"} anchor={anchor} busy={saving} backdropClose={choose && !saving} onClose={dismiss}>
      <div className="speaker-body">
        <p className="quick-quote"><time>{time(selected.start_seconds)}</time>　{selected.text}</p>
        {choose ? <>
          <div className="quick-current">
            <span>当前　<strong>{currentLabel}</strong>{legacyName && <small>（自定义姓名）</small>}</span>
            {!!active.key && <button type="button" className="ui-button speaker-manage" disabled={!canCorrect}
              onClick={() => switchTo('rename')}>修改姓名</button>}
          </div>
          <p>选择后仅更改本句的发言人。</p>
          {choices.length > 0 && <div className="quick-choices" role="group" aria-label="已有发言人">
            {([false, true] as const).map(older => {
              const items = choices.filter(item => original(item) === older);
              if (!items.length) return null;
              const buttons = items.map(item => {
                const key = choiceKey(item);
                const same = key === active.key;
                const legacy = !!item.name && item.label === item.name && reservedSpeakerName(item.name);
                const tone = speakerChoiceTone(item, basePalette);
                return <button type="button" className="ui-button quick-choice" key={key} disabled={same ? saving : !canCorrect}
                  aria-current={same || undefined} title={item.label} onClick={same ? dismiss : () => void moveTo(item)}>
                  <span className="speaker-dot" data-tone={tone} aria-hidden="true" />
                  <span className="quick-choice-label">{item.label}{legacy && <small>（自定义姓名）</small>}</span>
                  {same && <span className="quick-mark" aria-label="当前发言人">✓</span>}
                </button>;
              });
              return older ? <details className="quick-originals" key="old"><summary>原分组 · {items.length} 组</summary>{buttons}</details> : buttons;
            })}
          </div>}
          <button type="button" className="ui-button quick-create" disabled={!canCorrect}
            onClick={() => switchTo('create')}>
            <span className="quick-create-mark" aria-hidden="true">＋</span>新建发言人
          </button>
        </> : <>
          {rename && <p>本场「{currentLabel}」的 {count} 句发言将同步更新姓名，发言归属不变。</p>}
          <input className="ui-input" value={name} placeholder="输入姓名" aria-label="发言人姓名"
            data-modal-focus disabled={saving} onFocus={event => event.currentTarget.select()}
            onChange={event => { setName(event.currentTarget.value); setError(''); }}
            onKeyDown={event => {
              if (event.key === 'Enter' && !event.nativeEvent.isComposing) submit();
            }} />
          <div className="quick-actions">
            <button type="button" className="ui-button" disabled={saving} onClick={() => switchTo('choose')}>返回</button>
            <button type="button" className="ui-button accent" disabled={!name.trim() || !canCorrect || (rename && name.trim() === active.label)}
              onClick={submit}>{rename ? '保存姓名' : '确定'}</button>
          </div>
          {!rename && nextManual && <button type="button" className="ui-button speaker-manage"
            disabled={!canCorrect} onClick={() => void moveTo({ group: nextManual, label: groupName(nextManual) })}>暂不填写姓名，创建独立分组</button>}
        </>}
        {status && <InfoBar>{status}</InfoBar>}
        {choose && <div className="voice-wrap quick-links">
          <button type="button" className="ui-button speaker-manage" disabled={saving} onClick={() => setQuick(false)}>名单与分组</button>
          {!voice?.manual && moved && <button type="button" className="ui-button speaker-manage" disabled={!canCorrect} onClick={() => void moveTo()}>恢复自动分组</button>}
          {voice?.manual && <button type="button" className="ui-button speaker-manage" disabled={!canCorrect} onClick={() => void moveTo()}>恢复自动识别</button>}
          {undoGroupEntry != null && <button type="button" className="ui-button speaker-manage" disabled={!canCorrect}
            onClick={() => void correct('undo_group', undoGroupEntry)}>撤销上次分组操作</button>}
        </div>}
      </div>
    </Modal>;
  }
  return <Modal key="manage" className="speaker-modal speaker-management" title="名单与分组" busy={saving} backdropClose={false} onClose={dismiss} footer={<>
    <button type="button" className="ui-button" data-modal-close disabled={saving} onClick={dismiss}>{dirty ? '放弃修改' : '完成'}</button>
    {dirty && <button type="button" className="ui-button accent" disabled={saving || !connected || stale || !!invalid}
      onClick={() => void save()}>{editsGroups ? '保存名单与原分组' : '保存名单'}</button>}
  </>}>
    <div className="speaker-body">
      {selected && <section className="speaker-selected">
        <div className="quick-current">
          <span>当前　<strong>{speakerIdentity(speakers, selected.id).label}</strong></span>
          <button type="button" className="ui-button speaker-manage" disabled={!canCorrect}
            onClick={() => setQuick(true)}>更改发言人</button>
        </div>
        <p><time>{time(selected.start_seconds)}</time>　{selected.text}</p>
      </section>}
      {status && <InfoBar>{status}</InfoBar>}
      {dirty && reviewed && <p>请先保存名单或原分组的修改，再调整会后分组。</p>}
      {reviewed && <ReviewGroups speakers={speakers} entries={entries} enabled={canCorrect} busy={saving}
        selected={selected} status={status} clearError={() => setError('')}
        undo={() => void correct('undo_group', undoGroupEntry)}
        apply={({ scope, target, value, identity, anchor }) => {
          void correct(scope, target.id, value, { identity, anchor });
        }} />}
      {!entries.some(e => groupFor(e.id).group) &&
        <p>暂无分组。点击转写中的「未区分」可手动分组。</p>}
      <details className="speaker-fold" open={!reviewed || undefined}>
        <summary>参会人名单 <small>{participants.length ? participants.length + ' 人' : '未填写'}</small></summary>
        <Roster value={input} disabled={saving} onChange={text => { setInput(text); setError(''); }} />
      </details>
      {originals.length > 0 && <details className="speaker-fold" open={!reviewed || undefined}>
        <summary>{reviewed ? '原分组' : '本场分组'} <small>{originals.length} 组</small></summary>
        {reviewed && <p>原分组来自会中识别，编号与会后分组相互独立。指定姓名后，相关发言将优先使用原分组。</p>}
        {!participants.length && <p>请先在参会人名单中填写姓名，再为分组指定发言人。</p>}
        <p>选择「不指定姓名」可解除绑定，恢复原有识别结果。</p>
        <div className="speaker-groups">
          {originals.map(group => {
            const info = summaries.get(group);
            const boundName = draft.bindings[group] ?? '';
            const tone = boundName
              ? speakerGroupTone(group, boundName, effectivePalette)
              : info ? speakerStyle(speakers, info.first.id, effectivePalette).tone : group % 6;
            const focus = selected && speakerIdentity(speakers, selected.id).key === 'group:' + group;
            return <div className="speaker-row" key={group} data-current={!!focus}>
              <div className="speaker-row-info">
                <div className="speaker-row-head">
                  <span className="speaker-row-title">
                    <span className="speaker-dot" data-tone={tone} aria-hidden="true" />
                    <strong>{draft.display_names?.[boundName ? 'name:' + boundName : 'group:' + group] || boundName || groupName(group)}</strong>
                    {boundName && <span className="speaker-row-tag">{groupName(group)}</span>}
                  </span>
                  <small className="speaker-count">{info?.count ?? 0} 段</small>
                </div>
                {info && <p title={info.first.text}>{time(info.first.start_seconds)}　{info.first.text}</p>}
              </div>
              <select className="ui-select" value={boundName} aria-label={groupName(group) + '的姓名'} disabled={saving}
                onChange={event => change(group, event.currentTarget.value)}>
                <option value="">不指定姓名</option>
                {boundName && !participants.includes(boundName) && <option disabled value={boundName}>已移出名单</option>}
                {participants.map(person => <option key={person} value={person}>{person}</option>)}
              </select>
            </div>;
          })}
        </div>
      </details>}
    </div>
  </Modal>;
}
