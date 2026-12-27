import { useState } from 'react';
import { time } from '../../model';
import type { Speakers, TranscriptEntry } from '../../protocol/types';
import { Modal } from '../../ui/Modal';
import { InfoBar } from '../../ui/InfoBar';
import {
  reservedSpeakerName, reviewRows, speakerChoices, speakerIdentity, speakerPalette,
  type ReviewRow,
} from './speakers';
import { speakerGroupTone } from './speakerDisplay';

type Panel = 'group' | 'merge' | 'rename';
type Request = { scope: Panel; target: TranscriptEntry; value: string; identity?: string; anchor?: number };
type Props = {
  speakers: Speakers;
  entries: TranscriptEntry[];
  selected?: TranscriptEntry;
  enabled: boolean;
  busy: boolean;
  status: string;
  clearError: () => void;
  apply: (request: Request) => void;
  undo: () => void;
};

function groupTitle(row: ReviewRow) {
  const [who] = row.members.values();
  return row.members.size === 1 ? who.label : '会后分组 ' + row.group;
}
function description(row: ReviewRow) {
  if (row.members.size === 1) return '';
  return [...row.members.values()].map(member =>
    (member.person || member.alias ? member.label : '未指定') + ' ' + member.count + ' 句'
  ).join(' · ');
}

export function ReviewGroups(props: Props) {
  const { speakers, entries, enabled, selected, clearError, undo } = props;
  const [panel, setPanel] = useState<{ group: number; mode: Panel }>();
  const rows = reviewRows(speakers, entries);
  if (!rows.length) return null;
  const current = selected && speakerIdentity(speakers, selected.id);
  const palette = speakerPalette(speakers);
  const row = rows.find(r => r.group === panel?.group);
  function open(group: number, mode: Panel) {
    clearError();
    setPanel({ group, mode });
  }
  return <>
    <div className="review-heading">
      <strong>会后分组 <small>{rows.length} 组</small></strong>
      {speakers.undo_group_entry != null && <button className="ui-button speaker-manage"
        type="button" disabled={!enabled} onClick={undo}>撤销上次分组操作</button>}
    </div>
    <div className="speaker-groups">
      {rows.map(r => {
        const [member] = r.members.values();
        const uniform = r.members.size === 1;
        const tone = speakerGroupTone(r.group, uniform ? member.person : undefined, palette);
        return <div key={r.group} className="speaker-row review-row" data-group={r.group}
          data-current={current?.reviewed && current.group === r.group}>
          <div className="speaker-row-info">
            <div className="speaker-row-title">
              <span className="speaker-dot" data-tone={tone} aria-hidden="true" />
              <strong>{groupTitle(r)}</strong>
              {uniform && (member.person || member.alias) && <span className="speaker-row-tag">第 {r.group} 组</span>}
              <span className="speaker-count">{r.count} 句</span>
            </div>
            {!uniform && <p className="review-members">{description(r)}</p>}
            <p title={r.first.text}><time>{time(r.first.start_seconds)}</time>　{r.first.text}</p>
            {!r.editable && <p>每句都已单独指定，请在转写中更改。</p>}
          </div>
          <div className="review-actions">
            {r.editable && <button type="button" className="ui-button speaker-review" disabled={!enabled}
              onClick={() => open(r.group, 'group')}>指定发言人</button>}
            <button type="button" className="ui-button speaker-manage" disabled={!enabled}
              onClick={() => open(r.group, 'rename')}>修改姓名</button>
            {r.editable && rows.length > 1 && <button type="button" className="ui-button speaker-manage"
              disabled={!enabled} onClick={() => open(r.group, 'merge')}>合并分组</button>}
          </div>
        </div>;
      })}
    </div>
    {row && panel && <GroupAction {...props} row={row} rows={rows} mode={panel.mode}
      back={() => { clearError(); setPanel(undefined); }} />}
  </>;
}

function GroupAction({ row, rows, mode, back, speakers, entries, enabled, status, busy, apply, clearError }:
  Props & { row: ReviewRow; rows: ReviewRow[]; mode: Panel; back: () => void }) {
  const members = [...row.members.values()];
  const [key, setKey] = useState(members.length === 1 ? members[0].key : '');
  const [value, setValue] = useState('');
  const [custom, setCustom] = useState('');
  const [error, setError] = useState('');
  const names = speakerChoices(speakers).filter(item => item.name);
  const targets = rows.filter(r => r.group !== row.group && r.anchor !== undefined && r.members.size === 1);
  const destination = targets.find(r => String(r.group) === value);
  const member = row.members.get(key);
  const count = row.count - row.protectedCount;
  const merge = mode === 'merge';
  const rename = mode === 'rename';
  const title = merge ? '合并分组' : rename ? '修改姓名' : '指定发言人';
  const label = groupTitle(row);
  const canUse = merge ? !!destination : rename ? !!member && !!custom.trim() && custom.trim() !== member.label
    : !!value || !!custom.trim();
  function resetError() {
    clearError();
    setError('');
  }
  function submit() {
    if (!enabled || !canUse) return;
    if (rename && member && speakerIdentity(speakers, member.first.id).key === key) {
      if (reservedSpeakerName(custom)) return setError('该名称用于系统分组，请填写其他姓名。');
      apply({ scope: mode, target: member.first, identity: key, value: custom.trim() });
    } else if (row.editable && merge && destination) {
      apply({ scope: mode, target: row.editable, anchor: destination.anchor, value: '' });
    } else if (row.editable && mode === 'group') {
      const name = value || custom.trim();
      if (!value && reservedSpeakerName(name)) return setError('该名称用于系统分组，请填写其他姓名。');
      if (!value && names.some(n => n.label.toLowerCase() === name.toLowerCase() || n.name?.toLowerCase() === name.toLowerCase()))
        return setError('已有同名发言人，请从列表中选择。');
      if (!value && Object.values(speakers.settings.display_names ?? {}).includes(name))
        return setError('该姓名已用于其他分组，请使用合并分组。');
      apply({ scope: mode, target: row.editable, value: name });
    }
  }
  return <Modal className="speaker-modal" title={title} busy={busy} onClose={back}
    footer={<>
      <button className="ui-button" type="button" disabled={busy} onClick={back}>返回</button>
      <button className="ui-button accent" type="button" disabled={!canUse || !enabled} onClick={submit}>
        {merge ? '确认合并' : rename ? '保存姓名' : '确认指定'}
      </button>
    </>}>
    <div className="speaker-body review-edit">
      <strong>{label} · {row.count} 句</strong>
      {row.members.size > 1 && <p>{description(row)}</p>}
      {rename ? <>
        {members.length > 1 && <label>选择要改名的发言人
          <select className="ui-select" data-modal-focus value={key} disabled={busy}
            onChange={e => { setKey(e.currentTarget.value); setCustom(''); resetError(); }}>
            <option value="">选择发言人</option>
            {members.map(m => <option key={m.key} value={m.key}>{m.label} · 本组 {m.count} 句</option>)}
          </select>
        </label>}
        {member && <p>本场「{member.label}」的 {entries.filter(e => speakerIdentity(speakers, e.id).key === key).length} 句发言将同步更新姓名，发言归属不变。</p>}
      </> : <>
        <p>{merge ? '将 ' + count + ' 句移至目标分组。' : '为 ' + count + ' 句指定同一位发言人。'}
          {row.protectedCount > 0 && '保留 ' + row.protectedCount + ' 句单独指定的发言。'}</p>
        {merge ? <>
          {targets.length > 0 ? <label>合并到
            <select className="ui-select" data-modal-focus value={value} disabled={busy}
              onChange={e => { setValue(e.currentTarget.value); resetError(); }}>
              <option value="">选择目标分组</option>
              {targets.map(r => <option key={r.group} value={r.group}>第 {r.group} 组 · {groupTitle(r)} · {r.count} 句</option>)}
            </select>
          </label> : <p>暂无可合并的目标分组。</p>}
          {targets.length < rows.length - 1 && <p>有多位发言人的分组不能作为合并目标。请先在转写中调整归属。</p>}
          {destination && <p>合并后，「{groupTitle(destination)}」所在的第 {destination.group} 组共 {count + destination.count} 句。</p>}
        </> : !!names.length && <label>已有发言人
          <select className="ui-select" data-modal-focus disabled={busy} value={value}
            onChange={e => { setValue(e.currentTarget.value); setCustom(''); resetError(); }}>
            <option value="">选择发言人，或在下方填写姓名</option>
            {names.map(n => <option key={n.name} value={n.name}>{n.label}{n.name && reservedSpeakerName(n.name) && n.label === n.name ? '（自定义姓名）' : ''}</option>)}
          </select>
        </label>}
      </>}
      {!merge && <label>{rename ? '新姓名' : '新建发言人'}
        <input className="ui-input" placeholder="输入姓名" value={custom} disabled={busy || (rename && !member)}
          data-modal-focus={rename ? members.length === 1 || undefined : !names.length || undefined}
          onChange={e => { setCustom(e.currentTarget.value); setValue(''); resetError(); }} />
      </label>}
      {(status || error) && <InfoBar>{status || error}</InfoBar>}
    </div>
  </Modal>;
}
