import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import { isTauri } from '../../bridge';
import { time } from '../../model';
import { backend_call } from '../../protocol/client';
import type { MeetingData, SegmentEdit, SegmentInfo, SegmentSpeaker, TranscriptEntry } from '../../protocol/types';
import { notify } from '../../state/actions';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import type { PlayerControl } from '../playback/RecordingPlayer';
import { errorMessage } from '../settings/settingsOperations';
import { choiceKey, reservedSpeakerName, speakerChoices, speakerIdentity } from '../speakers/speakers';
import { fieldOffset, storedOffset, type TextTarget } from './selection';
import { initialCut, mergeTarget, suggestTime, validCut } from './segmentLogic';

type Mode = SegmentEdit['action']['kind'];
type Props = {
  meeting: MeetingData; target: TextTarget; cursor: number; locked: boolean;
  player?: RefObject<PlayerControl | null>; close: () => void;
};

export function SegmentTools(props: Props) {
  const { meeting, target, locked, cursor } = props;
  const { entry, meetingId } = target;
  const [info, setInfo] = useState<SegmentInfo>();
  const [error, setError] = useState('');
  const [mode, setMode] = useState<Mode>();
  useEffect(() => {
    if (locked) return;
    let active = true;
    setError('');
    void backend_call('transcript.segments', { meeting_id: meetingId })
      .then(data => { if (active) setInfo(data); })
      .catch(reason => { if (active) setError(errorMessage(reason)); });
    return () => { active = false; };
  }, [locked, meetingId, entry.id, meeting.speakers?.settings.revision]);
  const next = useMemo(() => mergeTarget(meeting, entry), [meeting, entry]);
  const offset = initialCut(entry.text, cursor);
  const canSplit = offset > 0 && entry.end_seconds - entry.start_seconds >= 0.12;
  const undo = info?.affected.includes(entry.id) && info.undo;
  if (error) return <InfoBar>{error}</InfoBar>;
  return <div className="segment-tools">
    <button className="ui-button" disabled={locked || !info || !canSplit} onClick={() => setMode('split')}
      title={canSplit ? '在文字中选择两位发言人的交接位置' : '本句过短，无法拆分'}>拆分本句</button>
    {next && <button className="ui-button" disabled={locked || !info} onClick={() => setMode('merge')}>与下一句合并</button>}
    {undo && <button className="ui-button" disabled={locked}
      onClick={() => setMode('undo')}>{undo === 'split' ? '撤销拆分' : '撤销合并'}</button>}
    {mode && info && <SegmentEditor {...props} mode={mode} info={info} next={next} initial={offset} cancel={() => setMode(undefined)} />}
  </div>;
}

function stamp(seconds: number) {
  const ms = Math.round(seconds * 1000);
  return time(Math.floor(ms / 1000)) + '.' + String(ms % 1000).padStart(3, '0');
}

function SegmentEditor({ meeting, target, info, next, mode, initial, locked, player, cancel, close }:
  Props & { mode: Mode; info: SegmentInfo; initial: number; next?: TranscriptEntry; cancel: () => void }) {
  // Pin the revisions shown when the editor opened. Never silently adopt new choices.
  const [snapshot] = useState({ meeting, info, next, initial });
  const { entry, meetingId, revision } = target;
  const speakers = snapshot.meeting.speakers;
  const split = mode === 'split';
  const merge = mode === 'merge';
  const title = split ? '拆分发言' : merge ? '合并发言' : snapshot.info.undo === 'split' ? '撤销拆分' : '撤销合并';
  const [offset, setOffset] = useState(initial);
  const [energy, setEnergy] = useState<number[]>();
  const [manualTime, setManualTime] = useState<number>();
  const [left, setLeft] = useState('keep');
  const [right, setRight] = useState('unknown');
  const [leftName, setLeftName] = useState('');
  const [rightName, setRightName] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [playing, setPlaying] = useState('');
  const preview = useRef<HTMLAudioElement | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  const changed = info.revision !== snapshot.info.revision || speakers?.settings.revision !== meeting.speakers?.settings.revision ||
    (merge && (next?.id !== snapshot.next?.id || next?.text !== snapshot.next?.text));
  const options = useMemo(() => speakers ? speakerChoices(speakers) : [], [speakers]);
  const known = speakers && speakerIdentity(speakers, entry.id);
  const suggested = suggestTime(entry, offset, energy ?? []);
  const at = manualTime ?? suggested.at;
  const min = Math.ceil((entry.start_seconds + 0.06) * 1000);
  const max = Math.floor((entry.end_seconds - 0.06) * 1000);
  const valid = validCut(entry.text, offset) && min <= max;
  const pending = split && energy === undefined;
  const disabled = busy || locked || changed || (split && (!valid || pending)) || (merge && !next);
  useEffect(() => {
    if (!split) return;
    const pos = fieldOffset(entry.text, snapshot.initial);
    field.current?.setSelectionRange(pos, pos);
    let active = true;
    void backend_call('transcript.segments', { meeting_id: meetingId, entry_id: entry.id })
      .then(result => { if (active) setEnergy(result.energy ?? []); })
      .catch(() => { if (active) setEnergy([]); });
    return () => { active = false; };
  }, [split, snapshot, meetingId, entry]);
  useEffect(() => () => { preview.current?.pause(); preview.current = null; }, []);
  function stop() {
    preview.current?.pause();
    preview.current = null;
    setPlaying('');
  }
  function listen(label: string, from: number, until: number) {
    stop();
    if (playing === label || !isTauri) return;
    player?.current?.pause();
    const track = entry.source_key.startsWith('live:system:') ? 'system' :
      entry.source_key.startsWith('live:mic:') ? 'microphone' : 'mix';
    const audio = new Audio(convertFileSrc(meetingId, 'recording') + '?track=' + track);
    preview.current = audio;
    const failed = () => {
      if (preview.current === audio) { stop(); setError('暂时无法试听，请检查会议录音。'); }
    };
    setPlaying(label);
    setError('');
    audio.onerror = failed;
    audio.onended = () => { if (preview.current === audio) stop(); };
    audio.currentTime = from;
    void audio.play().then(() => {
      const tick = () => {
        if (preview.current !== audio) { audio.pause(); return; }
        if (audio.currentTime >= until || audio.ended) stop();
        else requestAnimationFrame(tick);
      };
      tick();
    }).catch(failed);
  }
  function chooseOffset(node: HTMLTextAreaElement) {
    const value = storedOffset(entry.text, node.selectionStart);
    if (value !== offset) { stop(); setOffset(value); setManualTime(undefined); }
  }
  useEffect(() => {
    const node = field.current;
    if (!node) return;
    const selected = () => chooseOffset(node);
    node.addEventListener('select', selected);
    return () => node.removeEventListener('select', selected);
  });
  function adjust(ms: number) {
    stop();
    setManualTime(Math.min(max, Math.max(min, Math.round(ms))) / 1000);
  }
  function speaker(key: string, input: string): SegmentSpeaker {
    if (key === 'new') {
      const name = input.trim();
      if (!name || reservedSpeakerName(name)) throw new Error('请输入姓名，避免使用系统分组名称。');
      if (options.some(item => item.label === name || item.name === name)) throw new Error('已有同名发言人，请从列表中选择。');
      return { kind: 'name', name };
    }
    if (key === 'keep' || key === 'unknown') return { kind: key };
    const option = options.find(item => choiceKey(item) === key);
    if (option?.name) return { kind: 'name', name: option.name };
    if (option?.anchor !== undefined) return { kind: 'review', anchor: option.anchor };
    if (option?.group) return { kind: 'group', group: option.group };
    throw new Error('发言人已变更，请重新选择。');
  }
  async function save() {
    if (disabled) return;
    stop();
    setBusy(true);
    setError('');
    try {
      const action: SegmentEdit['action'] = split ? { kind: 'split', offset, at, left: speaker(left, leftName), right: speaker(right, rightName) }
        : merge && next ? { kind: 'merge', next: next.id, next_revision: snapshot.meeting.edits?.[next.id]?.revision ?? 0, speaker: speaker(left, leftName) }
        : { kind: 'undo' };
      await backend_call('transcript.segments', { meeting_id: meetingId,
        edit: { entry_id: entry.id, revision, speakers: speakers?.settings.revision ?? null, layout: snapshot.info.revision, action } });
      notify(split ? '已拆分为两句' : merge ? '已合并为一句' : '已恢复原来的分段');
      close();
    } catch (reason) { setError(errorMessage(reason)); setBusy(false); }
  }
  function turn(label: string, text: string, second = false) {
    return <section className="segment-turn">
      <div><strong>{label}</strong>
        {speakers && <select className="ui-select" aria-label={label + '发言人'} disabled={busy}
          value={second ? right : left} onChange={e => (second ? setRight : setLeft)(e.target.value)}>
          {!second && <option value="keep">{known?.label || '未区分'}（保留）</option>}
          {(second || known?.key) && <option value="unknown">未区分</option>}
          {options.filter(item => second || choiceKey(item) !== known?.key)
            .map(item => <option value={choiceKey(item)} key={choiceKey(item)}>{item.label}</option>)}
          <option value="new">＋ 新建发言人</option>
        </select>}
        {player && split && <button className="ui-button" disabled={busy || !valid || pending}
          onClick={() => listen(label, second ? at : Math.max(entry.start_seconds, at - 3),
            second ? Math.min(at + 3, entry.end_seconds) : at)}>{playing === label ? '停止' : '试听'}</button>}
      </div>
      {(second ? right : left) === 'new' && <input className="ui-input" aria-label={label + '新发言人姓名'}
        maxLength={40} placeholder="输入姓名" disabled={busy} value={second ? rightName : leftName}
        onChange={event => (second ? setRightName : setLeftName)(event.target.value)} />}
      <p>{text}</p>
    </section>;
  }
  return <Modal title={title} className="correction-dialog segment-dialog" busy={busy} onClose={cancel} footer={<>
    <button className="ui-button accent" disabled={disabled} onClick={() => void save()}>{split ? '拆分为两句' : merge ? '合并为一句' : title}</button>
    <button className="ui-button" disabled={busy} onClick={cancel}>取消</button>
  </>}>
    <div className="correction-body">
      {split ? <>
        <label className="correction-field">在两句之间点击，选择拆分位置
          <textarea data-modal-focus className="ui-textarea" readOnly disabled={busy} ref={field} rows={3}
            aria-label="拆分位置" value={entry.text} onPointerUp={e => chooseOffset(e.currentTarget)}
            onKeyUp={e => chooseOffset(e.currentTarget)} />
        </label>
        {valid ? <>
          {turn('前句', entry.text.slice(0, offset))}
          <div className="segment-time">
            <div><strong>{stamp(at)}</strong><small>{pending ? '正在查找停顿…' : manualTime !== undefined ? '已手动调整' :
              suggested.snapped ? '已对齐附近的停顿' : '按文字位置估算'}</small></div>
            <div>
              <button className="ui-button" disabled={busy || pending || at * 1000 <= min} onClick={() => adjust(at * 1000 - 100)}>−0.1 秒</button>
              <input aria-label="拆分时间" type="range" min={min} max={max} step="1" value={Math.round(at * 1000)}
                disabled={busy || pending} onChange={e => adjust(e.currentTarget.valueAsNumber)} />
              <button className="ui-button" disabled={busy || pending || at * 1000 >= max} onClick={() => adjust(at * 1000 + 100)}>+0.1 秒</button>
            </div>
          </div>
          {turn('后句', entry.text.slice(offset), true)}
        </> : <p role="status">请选择句子中间的位置，前后都需要有文字。</p>}
      </> : merge && next ? <>
        <p>{time(entry.start_seconds)} 与 {time(next.start_seconds)} 的两句将合并为同一位发言人的发言。</p>
        {turn('合并后', entry.text + next.text)}
      </> : <p>恢复这次操作前的文字、时间和发言人。</p>}
      {(split || merge) && <p>原录音、已有总结和问答保持不变。可在「修改」中撤销最近一次分段。</p>}
      {changed && <InfoBar severity="warning">转写或发言人已更新，请重新打开。</InfoBar>}
      {error && <InfoBar>{error}</InfoBar>}
    </div>
  </Modal>;
}
