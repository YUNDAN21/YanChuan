import { useEffect, useRef, useState } from 'react';
import { time } from '../../model';
import { backend_call } from '../../protocol/client';
import type { VoiceAnalysis, VoiceExcerpt, VoiceLibrary, VoiceRecording, VoiceSelection, VoiceRecommendation } from '../../protocol/types';
import { InfoBar } from '../../ui/InfoBar';
import { TaskProgress } from '../../ui/TaskProgress';
import { Modal } from '../../ui/Modal';
import { captureMicrophone, decodeAudio, maxRecordingSeconds, rate } from './voiceAudio';

const sources = { meeting: '历史会议', file: '导入录音', mic: '麦克风录制' };
type Source = keyof typeof sources;
type Selection = VoiceSelection | { clips: VoiceExcerpt[]; pcm: Int16Array };
const pageSize = 8;

function release(selection?: Selection) {
  if (selection && 'token' in selection) {
    void backend_call('voiceprints.release', { token: selection.token }).catch(() => {});
  }
}
function audioFor(selection: Selection, clip: VoiceExcerpt) {
  if ('token' in selection) return backend_call('voiceprints.preview', {token: selection.token, id: clip.id});
  return Promise.resolve(Array.from(selection.pcm.subarray(clip.start, clip.start + clip.length)));
}

export function AddVoiceDialog({ library, close, saved, listen, playing, stop }: {
  library: VoiceLibrary; close: () => void; saved: (name: string) => void;
  listen: (id: number, load: () => Promise<number[]>) => Promise<void>; playing?: number; stop: () => void;
}) {
  const [source, setSource] = useState<Source>('meeting');
  const [recordings, setRecordings] = useState<VoiceRecording[]>();
  const [historyError, setHistoryError] = useState('');
  const [meeting, setMeeting] = useState('');
  const [fileName, setFileName] = useState('');
  const [selection, setSelection] = useState<Selection>();
  const [analysis, setAnalysis] = useState<VoiceAnalysis>();
  const [group, setGroup] = useState<VoiceRecommendation>();
  const [notice, setNotice] = useState('');
  const [ids, setIds] = useState<number[]>([]);
  const [name, setName] = useState('');
  const [search, setSearch] = useState('');
  const [page, setPage] = useState(0);
  const [onlyPicked, setOnlyPicked] = useState(false);
  const [loading, setLoading] = useState('');
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [seconds, setSeconds] = useState(0);
  const [finish, setFinish] = useState<() => void>();
  const file = useRef<HTMLInputElement>(null);
  const job = useRef<AbortController | undefined>(undefined);
  const current = useRef<Selection | undefined>(undefined);
  const [revision] = useState(library.revision);
  const [previewing, setPreviewing] = useState<number>();
  const trimmed = name.trim();
  const duplicate = !!trimmed && library.people.some(person => person.name.toLowerCase() === trimmed.toLowerCase());
  const analyzing = analysis?.state === 'running';
  const clips = group?.clips ?? selection?.clips ?? [];
  const picked = clips.filter(c => ids.includes(c.id));
  const mismatch = picked.some(c => c.assigned && c.assigned !== trimmed);
  const needsRefresh = revision !== library.revision;
  const ready = !analyzing && !group?.existing && !saving && !loading && !duplicate && !needsRefresh && !mismatch && !!trimmed && picked.length >= 2 && picked.length <= 3;

  useEffect(() => {
    let active = true;
    void backend_call('voiceprints.recordings').then(items => {
      if (active) setRecordings(items);
    }).catch(e => {
      if (active) setHistoryError(e instanceof Error ? e.message : String(e));
    });
    return () => {
      active = false;
      job.current?.abort();
      release(current.current);
    };
  }, []);

  function cancelPreview() {
    stop();
    setPreviewing(undefined);
  }
  function clearSelection() {
    job.current?.abort();
    release(current.current);
    current.current = undefined;
    cancelPreview();
    setSelection(undefined);
    setAnalysis(undefined);
    setGroup(undefined);
    setNotice('');
    setName('');
    setLoading('');
    setMeeting('');
    setFileName('');
    setSearch('');
    setOnlyPicked(false);
    setPage(0);
    setIds([]);
    setError('');
  }
  async function prepare(label: string, load: (signal: AbortSignal) => Promise<Selection>) {
    clearSelection();
    const controller = new AbortController();
    job.current = controller;
    setLoading(label);
    try {
      const next = await load(controller.signal);
      if (controller.signal.aborted) { release(next); return; }
      if (next.clips.length < 2 && !('analyzing' in next && next.analyzing)) {
        release(next);
        setError('可选片段不足 2 段，请选择其他会议或录音。');
        setMeeting('');
        return;
      }
      current.current = next;
      setSelection(next);
      if ('token' in next) {
        if (next.analyzing) {
          setAnalysis({state:'running', label:'正在读取会议录音'});
          void poll(next.token, controller.signal);
        } else if (next.unavailable) {
          setNotice(next.unavailable);
        }
      }
    } catch (e) {
      if (!controller.signal.aborted) {
        setMeeting('');
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (!controller.signal.aborted) { setLoading(''); setFinish(undefined); }
    }
  }
  function chooseMeeting(meeting_id: string, refresh = false) {
    void prepare('正在读取会议…', () => backend_call('voiceprints.excerpts', {meeting_id, auto: true, refresh}));
    setMeeting(meeting_id);
  }
  function chooseGroup(next?: VoiceRecommendation) {
    cancelPreview();
    setGroup(next);
    setIds(next && !next.existing ? next.clips.map(c => c.id) : []);
    setName(next && !next.existing ? next.name : '');
    setSearch('');
    setOnlyPicked(false);
    setPage(0);
    setError('');
  }
  async function poll(token: string, signal: AbortSignal) {
    try {
      while (!signal.aborted) {
        const status = await backend_call('voiceprints.recommendations', {token});
        if (signal.aborted) return;
        setAnalysis(status);
        if (status.state === 'ready') {
          if (status.groups.length) chooseGroup(status.groups[0]);
          else setNotice('没有找到足够清晰的同一人发言。');
          return;
        }
        if (status.state !== 'running') return;
        await new Promise(resolve => setTimeout(resolve, 350));
      }
    } catch (e) {
      if (signal.aborted) return;
      setAnalysis(undefined);
      setNotice(e instanceof Error ? e.message : String(e));
    }
  }
  function manual() {
    if (analyzing && selection && 'token' in selection) {
      job.current?.abort();
      setAnalysis({state:'cancelled'});
      void backend_call('voiceprints.recommendations', {token: selection.token, cancel:true}).catch(() => {});
    }
    chooseGroup();
  }
  function record() {
    setSeconds(0);
    void prepare('正在连接麦克风…', async signal => {
      const blob = await captureMicrophone(signal, setSeconds, end => {
        setLoading('正在录制');
        setFinish(() => end);
      });
      signal.throwIfAborted();
      setFinish(undefined);
      setLoading('正在读取录音…');
      return decodeAudio(blob);
    });
  }
  async function preview(clip: VoiceExcerpt) {
    if (!selection) return;
    setError('');
    try {
      await listen(clip.id, async () => {
        setPreviewing(clip.id);
        try { return await audioFor(selection, clip); }
        finally { setPreviewing(v => v === clip.id ? undefined : v); }
      });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }
  async function save() {
    if (!selection || !ready) return;
    setSaving(true);
    cancelPreview();
    setError('');
    try {
      const params = {revision, name: trimmed};
      if ('token' in selection) {
        await backend_call('voiceprints.add', {...params, token: selection.token, ids});
      } else {
        const clips = picked.map(c => ({start: c.start, pcm: Array.from(selection.pcm.subarray(c.start, c.start + c.length))}));
        await backend_call('voiceprints.add', {...params, clips});
      }
      saved(trimmed);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setSaving(false);
    }
  }

  const query = search.trim().toLowerCase();
  const filtered = onlyPicked ? picked : clips.filter(c =>
    !query || (c.speaker + ' ' + c.text + ' ' + time(c.start / rate)).toLowerCase().includes(query));
  const pages = Math.ceil(filtered.length / pageSize);
  const message = needsRefresh ? '声纹库已更新，请重新打开添加窗口。'
    : duplicate ? '声纹库中已有这个姓名。'
    : trimmed && mismatch ? '部分发言已指定其他姓名，请核对后再保存。' : error;
  const showForm = selection && !analyzing && !group?.existing && clips.length >= 2;
  const footer = <div className="voice-footer">
    {message && <InfoBar>{message}</InfoBar>}
    {showForm && <div className="voice-footer-bar">
      <label className="voice-footer-name"><span>姓名</span>
        <input aria-label="发言人姓名" className="ui-input" maxLength={40} placeholder="输入姓名" disabled={saving}
          value={name} onChange={e => { setName(e.target.value); setError(''); }} />
      </label>
      <span className="voice-footer-count" role="status">已选 {picked.length} 段</span>
      <button type="button" className="ui-button accent" disabled={!ready} onClick={() => void save()}>
        {saving ? '正在保存…' : '保存声纹'}
      </button>
    </div>}
  </div>;

  return <Modal title="添加声纹" className="speaker-modal voice-modal voice-add" busy={saving}
    onClose={close} footer={showForm || message ? footer : undefined}>
    <div className="speaker-body">
      <div className="voice-sources" data-modal-tablist role="group" aria-label="录音来源">
        {(Object.keys(sources) as Source[]).map(key => <button key={key} type="button" className="ui-button"
          aria-pressed={source === key} disabled={!!finish || saving || !!loading}
          onClick={() => { if (key !== source) { clearSelection(); setSource(key); } }}>{sources[key]}</button>)}
      </div>
      {source === 'meeting' && <>
        <p>选择会议后，言川会按发言人推荐录音片段。原会议记录保持不变。</p>
        {historyError ? <InfoBar>{historyError}</InfoBar> : recordings?.length === 0 ? <p>暂无可用的会议录音。可以导入录音或用麦克风录制。</p> :
          <select className="ui-select" aria-label="选择历史会议" value={meeting} disabled={saving || !!loading || !recordings}
            onChange={e => chooseMeeting(e.target.value)}>
            <option value="" disabled>{recordings ? '选择一场会议' : '正在读取会议…'}</option>
            {recordings?.map(item => <option key={item.id} value={item.id}>
              {item.title || '未命名会议'} · {new Date(item.started_at).toLocaleString('zh-CN', {dateStyle:'short',timeStyle:'short'})}
            </option>)}
          </select>}
      </>}
      {source === 'file' && <>
        <p>选择一段清晰的单人录音，建议 15～30 秒。支持 WAV、MP3 等格式，文件不超过 32 MB。</p>
        <input hidden ref={file} type="file" accept="audio/*,.wav,.mp3,.m4a,.ogg,.opus,.flac,.webm" onChange={e => {
          const selected = e.target.files?.[0];
          e.target.value = '';
          if (!selected) return;
          void prepare('正在读取录音…', () => decodeAudio(selected));
          setFileName(selected.name);
        }}/>
        <div className="voice-wrap">
          <button type="button" className="ui-button" disabled={!!loading || saving} onClick={() => file.current?.click()}>
            {fileName ? '重新选择' : '选择录音文件'}
          </button>
          <span className="voice-file-name">{fileName}</span>
        </div>
      </>}
      {source === 'mic' && <>
        <p>请对着默认麦克风连续说几句话。建议录制 15 秒，30 秒后自动停止。录音仅用于本次添加声纹。</p>
        <div className="voice-wrap">
          {finish ? <>
            <button type="button" className="ui-button" onClick={finish}>停止录制</button>
            <span className="voice-mic-time">正在录制 · {seconds} / {maxRecordingSeconds} 秒</span>
          </> : <button type="button" className="ui-button" disabled={!!loading || saving} onClick={record}>
            {selection ? '重新录制' : '开始录制'}
          </button>}
        </div>
      </>}
      {!finish && loading && <p role="status">{loading}</p>}
      {source === 'meeting' && selection && <>
        {analyzing ? <>
          <TaskProgress name="会议录音分析进度" label={analysis.label} percent={analysis.percent}
            detail={analysis.total ? analysis.current + ' / ' + analysis.total : undefined}/>
          {selection.clips.length >= 2 && <div className="voice-history-actions">
            <button type="button" className="ui-button" onClick={manual}>停止分析，手动选段</button>
          </div>}
        </> : <>
          <div className="voice-history-actions">
            <strong>{group ? '推荐片段' : '手动选段'}</strong>
            {group && analysis?.state === 'ready' && analysis.reused && <span>已加载上次结果</span>}
            {group && selection.clips.length >= 2 &&
              <button type="button" className="ui-button" disabled={saving} onClick={manual}>手动选段</button>}
            {!group && analysis?.state === 'ready' && analysis.groups.length > 0 &&
              <button type="button" className="ui-button" disabled={saving}
                onClick={() => chooseGroup(analysis.groups[0])}>查看推荐</button>}
            <button type="button" className="ui-button" disabled={saving}
              onClick={() => chooseMeeting(meeting, true)}>重新分析</button>
          </div>
          {notice && <p role="status">{notice}{selection.clips.length < 2 ? '请换一场会议。' : '可以手动选择片段。'}</p>}
          {group && analysis?.state === 'ready' && <>
            <div className="voice-history-people" role="group" aria-label="按发言人查看推荐片段">
              {analysis.groups.map(g => <button key={g.group} type="button" className="ui-button"
                aria-pressed={g === group} disabled={saving}
                onClick={() => { if (group !== g) chooseGroup(g); }}>
                {g.existing || g.name || '发言人 ' + g.group}
                <span>{g.existing ? '已有声纹' : g.clips.length + ' 段'}</span>
              </button>)}
            </div>
            <p>{group.existing ? '这组声音与「' + group.existing + '」的声纹相似，无需重复添加。'
              : '请试听，确认所选片段来自同一人，再填写姓名并保存。'}</p>
          </>}
        </>}
      </>}
      {!analyzing && clips.length >= 2 && <>
        {!group && <p>请试听并勾选同一人的 2～3 段发言，每段至少包含 2 秒清晰人声。</p>}
        {!group && (clips.length > pageSize || (source === 'meeting' && clips.length > 4)) && <div className="voice-wrap voice-filter">
          <input className="ui-input" type="search" placeholder={source === 'meeting' ? '搜索姓名、发言或时间' : '搜索片段开始时间'}
            aria-label="搜索片段" value={search} disabled={saving || onlyPicked} onChange={e => {setSearch(e.target.value);setPage(0);}}/>
          <label className="speaker-toggle"><input type="checkbox" checked={onlyPicked} disabled={saving}
            onChange={e => { setOnlyPicked(e.target.checked); setPage(0); }}/>只看已选</label>
          {pages > 1 && <div className="voice-pages">
            <button type="button" className="ui-button" disabled={!page || saving} onClick={() => setPage(page - 1)}>上一页</button>
            <span>{page + 1}/{pages}</span>
            <button type="button" className="ui-button" disabled={page + 1 >= pages || saving} onClick={() => setPage(page + 1)}>下一页</button>
          </div>}
        </div>}
        <div className="voice-options" key={(group?.group ?? 'manual') + '-' + page + '-' + query + onlyPicked}>
          {!filtered.length && <p>{onlyPicked ? '尚未选择片段。' : '没有符合条件的片段。'}</p>}
          {filtered.slice(page * pageSize, (page + 1) * pageSize).map(c => {
            const checked = ids.includes(c.id);
            const label = '选择 ' + time(c.start / rate) + ' 的发言片段';
            return <div className="voice-sample" key={c.id}>
              <input type="checkbox" id={'voice-direct-' + c.id} aria-label={label} className="voice-sample-check"
                checked={checked} disabled={saving || !!group?.existing || (!checked && picked.length >= 3)}
                onChange={() => {
                  if (!checked && !trimmed && c.assigned) setName(c.assigned);
                  setIds(checked ? ids.filter(id => id !== c.id) : [...ids,c.id]);
                  setError('');
                }}/>
              <label className="voice-sample-main" htmlFor={'voice-direct-' + c.id}>
                <span className="voice-sample-meta">
                  <time>{time(c.start / rate)}</time><span>{(c.length / rate).toFixed(1)} 秒</span>
                  {c.score != null && <span>质量 {c.score.toFixed(1)} 分</span>}
                  {c.speaker && <strong>{c.speaker}</strong>}
                  {c.track !== 'mix' && <span>{c.track === 'system' ? '系统声音' : '麦克风'}</span>}
                </span>
                {c.text && <p>{c.text}</p>}
              </label>
              <button type="button" className="ui-button" aria-pressed={playing === c.id} disabled={saving}
                onClick={() => void preview(c)}>{playing === c.id ? previewing === c.id ? '加载中…' : '停止' : '试听'}</button>
            </div>;
          })}
        </div>
      </>}
    </div>
  </Modal>;
}
