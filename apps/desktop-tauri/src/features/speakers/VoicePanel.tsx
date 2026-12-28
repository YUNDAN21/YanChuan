import { useEffect, useMemo, useRef, useState } from 'react';
import { backend_call, pick_folder } from '../../protocol/client';
import { subscribeEvent } from '../../state/events';
import { DownloadProgress, TaskProgress } from '../../ui/TaskProgress';
import type { VoiceLibrary, VoiceProgress, MeetingData, ModelDownload } from '../../protocol/types';
import { AddVoiceDialog } from './AddVoiceDialog';
import { Modal } from '../../ui/Modal';
import { InfoBar } from '../../ui/InfoBar';
import { time } from '../../model';
import { conflictingAssignment, reviewedNames, speakerPalette } from './speakers';
import {
  hasVoicePanelDraft,
  postMeetingAnalyzeBlockReason,
  speakerGroupTone,
  voiceModelBadge,
} from './speakerDisplay';

type VoiceTab = 'meeting' | 'library';

// These tier values are part of the existing service protocol.
const tierLabels: Record<string, string> = { '核心': '手动确认', '稳定': '已验证', '候选': '待验证' };

export function VoicePanel({meeting, live, close, initialTab, progress}: {
  progress?: VoiceProgress;
  meeting?: MeetingData | null; live: boolean; close: () => void; initialTab?: VoiceTab;
}) {
  const [tab, setTab] = useState<VoiceTab>(meeting ? initialTab ?? 'meeting' : 'library');
  const [adding, setAdding] = useState(false);
  const [playingId, setPlayingId] = useState<number>();
  const [data,setData]=useState<VoiceLibrary>();
  const [names,setNames]=useState<Record<string,string>>({});
  const [excluded,setExcluded]=useState<number[]>([]);
  const [error,setError]=useState('');
  const [saved, setSaved] = useState('');
  const [working,setWorking]=useState(false);
  const [discard, setDiscard] = useState<'close' | 'restart'>();
  const [remove,setRemove]=useState('');
  const [activeGroup, setActiveGroup] = useState<number | null>(null);
  const [openGroup, setOpenGroup] = useState<number | 'closed' | null>(null);
  const playing=useRef<AudioContext|null>(null);
  const current=useRef(0);
  const latestDownload = useRef<ModelDownload | undefined>(undefined);
  const id=meeting?.metadata.id;
  const reviewed = useMemo(() => reviewedNames(meeting?.speakers), [meeting?.speakers]);
  const palette = useMemo(() => speakerPalette(meeting?.speakers), [meeting?.speakers]);
  async function refresh(){
    const seq=++current.current;
    const before = latestDownload.current;
    const next=await backend_call('voiceprints.list');
    if(seq!==current.current)return;
    const newer = latestDownload.current;
    setData(newer && before !== newer ? { ...next, download: newer } : next);
  }
  async function run(action:()=>Promise<unknown>){
    if(working)return;
    setWorking(true);setError('');setSaved('');
    try{await action();await refresh()}catch(e){setError(e instanceof Error?e.message:String(e))}
    finally{setWorking(false)}
  }
  useEffect(()=>{
    const stopDownload = subscribeEvent('models.download', download => {
      latestDownload.current = download;
      setData(value => value && { ...value, download });
      if (download.state !== 'downloading') void refresh().catch(e => setError(String(e)));
    });
    void refresh().catch(e=>setError(String(e)));
    return () => { current.current++; stopDownload(); };
  },[]);
  useEffect(()=>{
    if((!data?.busy&&data?.download.state!=='downloading')||working)return;
    let cancelled=false;
    let timer=window.setTimeout(poll,1800);
    async function poll(){
      try { await refresh(); } catch(e){ if(!cancelled)setError(String(e)); }
      finally { if(!cancelled) timer=window.setTimeout(poll,1800); }
    }
    return ()=>{cancelled=true;window.clearTimeout(timer)};
  },[data?.busy,data?.download.state,working]);
  const active=!!id && data?.meeting===id;
  const generation=data?.generation??0;
  const revision=data?.revision??0;
  // Polling recovers missed events. Only prefer a push from the same task.
  const stage = progress?.busy && progress.meeting_id === id && progress.generation === generation
    ? progress : data;
  useEffect(() => {
    setExcluded([]);
    setNames({});
    setRemove('');
    setActiveGroup(null);
    setOpenGroup(null);
  }, [id, generation]);
  useEffect(() => {
    setPlayingId(undefined);
    return () => {
      const ctx = playing.current;
      playing.current = null;
      if (ctx && ctx.state !== 'closed') void ctx.close();
    };
  }, [tab, id, generation, active, live]);
  function stop() {
    const ctx = playing.current;
    playing.current = null;
    setPlayingId(undefined);
    if (ctx && ctx.state !== 'closed') void ctx.close();
  }
  async function listen(clip: number, load?: () => Promise<number[]>) {
    stop();
    if ((!id && !load) || playingId === clip) return;
    setError('');
    let ctx: AudioContext | undefined;
    try {
      const audio = ctx = new AudioContext();
      playing.current = audio;
      setPlayingId(clip);
      const samples = load ? await load() : await backend_call('voiceprints.clip', {meeting_id: id!, generation, id: clip});
      if (playing.current !== audio) return;
      const buffer = audio.createBuffer(1, samples.length, 16000);
      buffer.getChannelData(0).set(samples.map(sample => sample / 32768));
      const play = audio.createBufferSource();
      play.buffer = buffer;
      play.connect(audio.destination);
      play.onended = () => { if (playing.current === audio) stop(); };
      play.start();
    } catch (e) {
      if (ctx && playing.current !== ctx) return;
      stop();
      if (load) throw e;
      setError(e instanceof Error ? e.message : String(e));
    }
  }
  const locked=working||!!data?.busy;
  const addDisabled = live || data?.busy ? '当前任务结束后可添加声纹。'
    : !data?.enabled ? '请先启用本机声纹识别。'
    : !data.ready ? '请先安装声纹识别模型和组件。' : '';
  const clips = data?.groups;
  const excerpts = useMemo(() => {
    const result = new Map<number, string>();
    if (!active || !meeting || !clips || tab !== 'meeting') return result;
    for (const group of clips) for (const item of group.items) {
      let best = 0;
      for (const entry of meeting.entries) {
        if (entry.start_seconds >= item.end || entry.end_seconds <= item.start) continue;
        const overlap = Math.min(entry.end_seconds, item.end) - Math.max(entry.start_seconds, item.start);
        if (overlap > best) { best = overlap; result.set(item.id, entry.text); }
      }
    }
    return result;
  }, [meeting?.entries, clips, active, tab]);
  useEffect(() => {
    if (playingId !== undefined && !clips?.some(group => group.items.some(item => item.id === playingId))) stop();
  }, [playingId, clips]);
  const enrollGroups = !live && active && id && data ? data.groups : [];
  const enrollGroupIdsKey = id && enrollGroups.length
    ? `${id}:${generation}:${enrollGroups.map(item => item.group).join(',')}`
    : '';
  useEffect(() => {
    if (!enrollGroups.length) {
      setActiveGroup(null);
      setOpenGroup(null);
      return;
    }
    setActiveGroup(prev => (prev !== null && enrollGroups.some(item => item.group === prev) ? prev : enrollGroups[0].group));
    setOpenGroup(prev => (typeof prev === 'number' && enrollGroups.some(item => item.group === prev) ? prev : null));
  }, [enrollGroupIdsKey]);

  const effectiveOpenGroup = openGroup === 'closed'
    ? null
    : (openGroup !== null && enrollGroups.some(item => item.group === openGroup)
      ? openGroup
      : enrollGroups[0]?.group ?? null);

  const groupViews = enrollGroups.map(({ group, items }) => {
    const key = 'group:' + generation + ':' + group;
    const label = reviewed.get(group);
    const tone = speakerGroupTone(group, label || undefined, palette);
    const name = names[key] ?? label ?? '';
    const samples = items.map(item => ({ item, conflict: conflictingAssignment(item, name) }));
    const ids = samples.filter(({ item, conflict }) => !conflict && !excluded.includes(item.id))
      .map(({ item }) => item.id);
    const conflictCount = samples.filter(({ conflict }) => !!conflict).length;
    const duplicate = !!data?.people.some(p => p.name.toLowerCase() === name.trim().toLowerCase());
    return { group, key, label, tone, name, items, samples, ids, conflictCount, duplicate };
  });
  const activeView = groupViews.find(item => item.group === activeGroup) ?? groupViews[0];
  const multiGroup = groupViews.length > 1;

  const activeItemIds = new Set(enrollGroups.flatMap(g => g.items.map(item => item.id)));
  const activeGroupKeys = new Set(groupViews.map(g => g.key));
  const draftNames: Record<string, string> = {};
  for (const [key, value] of Object.entries(names)) {
    if (!key.startsWith('group:') || activeGroupKeys.has(key)) draftNames[key] = value;
  }
  const hasDraft = hasVoicePanelDraft({
    excludedCount: excluded.filter(sampleId => activeItemIds.has(sampleId)).length,
    removeId: remove,
    names: draftNames,
    reviewedNames: reviewed,
    people: data?.people ?? [],
  });
  const modelBadge = data ? voiceModelBadge(data) : null;
  const analyzeBlocked = postMeetingAnalyzeBlockReason(meeting, live);
  const analyzeDisabled = locked || live || !!analyzeBlocked || !data?.full || data?.runtime_ready === false;
  const analyzeText = live
    ? '录制或导入结束后可重新识别发言人。'
    : analyzeBlocked
      ? analyzeBlocked
      : data?.busy && !active
        ? '正在识别另一场会议的发言人，请稍候。'
        : active && data?.status
          ? data.status
          : meeting?.speakers
            ? '重新识别会保留手动指定的姓名。'
            : '根据原录音或导入的文件，在转写中为每段标注发言人。';

  const canEnroll = !!(
    tab === 'meeting' &&
    activeView &&
    id &&
    data?.enabled &&
    !locked &&
    !live &&
    activeView.ids.length >= 2 &&
    activeView.ids.length <= 3 &&
    !activeView.duplicate &&
    activeView.name.trim()
  );

  function enrollActive() {
    if (!activeView || !id || !canEnroll) return;
    const trimmed = activeView.name.trim();
    const enrolledKey = activeView.key;
    const enrolledIds = new Set(activeView.items.map(item => item.id));
    const { group, ids } = activeView;
    void run(async () => {
      try {
        await backend_call('voiceprints.enroll', { meeting_id: id, revision, generation, group, ids, name: trimmed });
      } catch (e) {
        await refresh().catch(() => {});
        throw e;
      }
      setNames(prev => {
        if (!(enrolledKey in prev)) return prev;
        const next = { ...prev };
        delete next[enrolledKey];
        return next;
      });
      setExcluded(prev => prev.filter(sampleId => !enrolledIds.has(sampleId)));
      setSaved('已保存「' + trimmed + '」的声纹。');
    });
  }

  function toggleGroup(group: number) {
    if (effectiveOpenGroup === group) {
      setOpenGroup('closed');
      setActiveGroup(group);
    } else {
      setOpenGroup(group);
      setActiveGroup(group);
    }
  }

  const enrollNotices: string[] = [];
  if (tab === 'meeting' && activeView && data) {
    if (!data.enabled) enrollNotices.push('请先在「声纹库与模型」中启用声纹识别');
    else if (activeView.duplicate) enrollNotices.push('声纹库中已存在同名记录，请核对姓名');
    if (activeView.conflictCount > 0) enrollNotices.push(`${activeView.conflictCount} 段已标为他人，未选用`);
  }
  const enrollNotice = enrollNotices.join(' · ');
  const countInvalid = !!activeView && (activeView.ids.length < 2 || activeView.ids.length > 3);

  const dismiss = () => { if (!working) { if (hasDraft) setDiscard('close'); else close(); } };
  const restart = () => {
    if (!id || analyzeDisabled) return;
    void run(async () => {
      await backend_call('speakers.analyze', { meeting_id: id });
      setExcluded([]); setNames({}); setRemove('');
    });
  };
  const footer = tab === 'meeting' && activeView ? (
    <div className="voice-footer">
      {(multiGroup || enrollNotice) && (
        <div className="voice-footer-meta" aria-live="polite">
          {multiGroup && (
            <span className="voice-footer-target">
              <span className="speaker-dot" data-tone={activeView.tone} aria-hidden="true" />
              <span><strong>会后分组 {activeView.group}</strong>{activeView.label && activeView.name.trim() !== activeView.label ? ` · 原标注为${activeView.label}` : ''}</span>
            </span>
          )}
          {enrollNotice && <span className="voice-footer-notice" data-warn="true">{enrollNotice}</span>}
        </div>
      )}
      <div className="voice-footer-bar">
        <label className="voice-footer-name">
          <span>姓名</span>
          <input
            aria-label={multiGroup ? `会后分组 ${activeView.group} 发言人姓名` : '发言人姓名'}
            disabled={locked}
            className="ui-input"
            value={activeView.name}
            placeholder="输入姓名"
            onChange={e => {
              const value = e.currentTarget.value;
              setNames(prev => ({ ...prev, [activeView.key]: value }));
            }}
            onKeyDown={e => {
              if (e.key === 'Enter' && !e.nativeEvent.isComposing && canEnroll) enrollActive();
            }}
          />
        </label>
        <span className="voice-footer-count" aria-live="polite" data-invalid={countInvalid ? 'true' : undefined}>
          已选 {activeView.ids.length} 段{countInvalid ? ' · 需 2～3 段' : ''}
        </span>
        <div className="voice-footer-actions">
          <button type="button" className="ui-button accent" disabled={!canEnroll} onClick={enrollActive}>保存声纹</button>
          <button type="button" className="ui-button" data-modal-close disabled={working} onClick={dismiss}>关闭</button>
        </div>
      </div>
    </div>
  ) : (
    <button type="button" className="ui-button" data-modal-close disabled={working} onClick={dismiss}>关闭</button>
  );

  return <Modal title="发言人识别" className="speaker-modal voice-modal" busy={working}
    backdropClose={!working && !hasDraft} onClose={dismiss} footer={footer}>
    <div className="speaker-body">
      <div className="voice-tabs" role="tablist" aria-label="发言人识别设置">
        {meeting && <button type="button" className="ui-button" role="tab" aria-selected={tab === 'meeting'}
          onClick={() => { setTab('meeting'); setRemove(''); }}>本场识别{active && data?.groups.length ? ' · ' + data.groups.length + ' 组' : ''}</button>}
        <button type="button" className="ui-button" role="tab" aria-selected={tab === 'library'}
          onClick={() => setTab('library')}>声纹库与模型</button>
      </div>
      {error && <InfoBar>{error}</InfoBar>}
      {saved && <p role="status">{saved}</p>}
      {!data && !error && <p role="status">正在读取声纹库…</p>}
      {data && (tab === 'meeting' ? <>
        {(!data.full || !data.enabled) && <div className="voice-wrap voice-notice-bar">
          <p>{data.runtime_ready === false ? '缺少声纹识别组件，请修复安装。' : !data.enabled && data.full ? '当前只区分发言人。如需匹配姓名或保存声纹，请开启声纹识别。' : '会后识别所需的模型文件不完整。请在「声纹库与模型」中下载模型或选择已有的模型文件夹。'}</p>
          <button type="button" className="ui-button" onClick={() => setTab('library')}>声纹库与模型</button>
        </div>}
        {meeting && id && <div className="voice-analyze">
          <div className="voice-analyze-info">
            {!live && active && data.busy && stage
              ? <TaskProgress name="当前识别阶段进度" label={stage.status} percent={stage.percent} />
              : <p>{analyzeText}</p>}
          </div>
          {data.busy && active && !live
            ? <button type="button" className="ui-button" disabled={working} onClick={() => void run(() => backend_call('speakers.cancel', { meeting_id: id, generation }))}>停止识别</button>
            : <button type="button" className="ui-button" disabled={analyzeDisabled}
                onClick={() => hasDraft ? setDiscard('restart') : restart()}>{meeting.speakers ? '重新识别' : '开始识别'}</button>}
        </div>}
        {!live && meeting?.recording_path && !meeting.metadata.file_progress && meeting.metadata.status !== 'ended' &&
          <p>本场录制未正常结束，仅识别已转写的部分。中断标记会保留。</p>}
        {id && data.enabled && data.restore_meeting === id && !groupViews.length && !live && !analyzeBlocked &&
          <div className="voice-analyze">
            <p className="voice-analyze-info">选择同一人的 2～3 段发言，确认后保存到本机声纹库。</p>
            <button type="button" className="ui-button" disabled={analyzeDisabled}
              onClick={() => void run(() => backend_call('speakers.analyze', { meeting_id: id, restore: true }))} title="从本场录音中加载发言片段，保留当前分组和姓名。">添加声纹</button>
          </div>}
        {groupViews.length > 0 && <section className="voice-enroll-section">
          <div className="voice-enroll-head">
            <strong>保存到本机声纹库</strong>
            {!meeting?.recording_path && !meeting?.metadata.file_progress &&
              <p role="status">本场未保存录音。如需添加声纹，请在切换会议或退出前保存。</p>}
            <p>选择同一人的 2～3 段清晰发言，分数越高越适合保存。下次会议可自动匹配姓名。</p>
          </div>
          <div className="voice-enroll-list">
            {groupViews.map(({ group, key, label, tone, name, items, samples, ids }) => {
              const isActive = activeView?.group === group;
              const isOpen = effectiveOpenGroup === group;
              const displayName = name.trim() || label || '未命名';
              const metaText = multiGroup || ids.length !== items.length
                ? `已选 ${ids.length}/${items.length} 段`
                : `${items.length} 段`;
              return <div key={key} className="voice-box voice-group" data-open={isOpen ? 'true' : undefined}
                data-active={isActive ? 'true' : undefined} data-multi={multiGroup ? 'true' : undefined}>
                <button type="button" className="voice-summary" aria-expanded={isOpen} onClick={() => toggleGroup(group)}>
                  <span className="voice-summary-lead">
                    <span className="speaker-dot" data-tone={tone} aria-hidden="true" />
                    <span className="voice-summary-name">{displayName}</span>
                    <span className="voice-summary-sub">会后分组 {group}</span>
                  </span>
                  <span className="voice-summary-meta">{metaText}</span>
                </button>
                {isOpen && <div className="voice-group-body">
                  {samples.map(({ item: x, conflict }) => {
                    const checkId = `voice-sample-${generation}-${group}-${x.id}`;
                    return <div className="voice-sample" key={x.id} title={'同组声音相似度 ' + x.agreement.toFixed(2) + '，与其他组的相似度差值 ' + x.margin.toFixed(2) + '，音质 ' + x.quality.toFixed(2)}>
                      <input id={checkId} className="voice-sample-check" type="checkbox" disabled={locked || !!conflict} checked={ids.includes(x.id)}
                        aria-label={'选择 ' + time(x.start) + ' 的发言片段'}
                        aria-describedby={conflict ? 'assigned-' + x.id : undefined}
                        onChange={e => {
                          setActiveGroup(group);
                          const checked = e.currentTarget.checked;
                          setExcluded(prev => checked ? prev.filter(v => v !== x.id) : (prev.includes(x.id) ? prev : [...prev, x.id]));
                        }} />
                      <label htmlFor={checkId} className="voice-sample-main">
                        <span className="voice-sample-meta">
                          <time>{time(x.start)}</time>
                          <span>{x.seconds.toFixed(1)} 秒</span>
                          <strong>{x.score.toFixed(1)} 分</strong>
                        </span>
                        <p>{excerpts.get(x.id) ?? '此片段无对应转写'}</p>
                        {conflict && <span className="sample-conflict" id={'assigned-' + x.id}>
                          未选用此片段。{time(conflict.start)} 开始的发言{conflict.name ? '已标为「' + conflict.name + '」' : '已手动分组'}。
                        </span>}
                      </label>
                      <div className="voice-sample-action">
                        {x.audio && <button type="button" className="ui-button" aria-pressed={playingId === x.id} disabled={working}
                          onClick={() => { setActiveGroup(group); void listen(x.id); }}>{playingId === x.id ? '停止' : '试听'}</button>}
                      </div>
                    </div>;
                  })}
                </div>}
              </div>;
            })}
          </div>
        </section>}
      </> : <>
        <div className="voice-wrap"><label className="speaker-toggle"><input type="checkbox" checked={data.enabled} disabled={locked||live}
          onChange={e=>{const enabled=e.currentTarget.checked;void run(()=>backend_call('voiceprints.configure',{revision,enabled,models:data.models}))}}/>
          启用本机声纹识别</label>
          {modelBadge && <span className="voice-pill" data-state={modelBadge.state}>{modelBadge.text}</span>}
          <button type="button" className="ui-button" disabled={locked||live} title={data.models} onClick={()=>void run(async()=>{
            const models=await pick_folder();if(models)await backend_call('voiceprints.configure',{revision,enabled:data.enabled,models});
          })}>选择模型文件夹</button>
        </div>
        <p>在设置中开启「自动区分发言人」和声纹识别后，可自动匹配姓名。声纹仅保存在当前 Windows 账户下，删除会议不影响已保存的声纹。</p>
        {data.runtime_ready === false && <InfoBar severity="warning">缺少声纹识别组件。请修复安装，已下载的模型可以继续使用。</InfoBar>}
        {data.runtime_ready !== false && !data.full&&<p className="voice-path">需要 campplus.onnx、segmentation.onnx 和 eres2net.onnx。当前目录为 {data.models}</p>}
        {data.runtime_ready !== false && !data.full&&<div className="voice-wrap">
          {data.download.state==='downloading'?<><DownloadProgress download={data.download} />{data.download.target==='speakers'&&<button type="button" className="ui-button" disabled={working || data.download.generation === undefined} onClick={()=>void run(async () => {
            if (data.download.generation !== undefined) await backend_call('models.cancel',{target:'speakers',generation:data.download.generation});
          })}>取消下载</button>}</>:
            <>
              <button type="button" className="ui-button" disabled={locked||live} onClick={()=>void run(()=>backend_call('voiceprints.download',{revision}))}>下载模型</button>
              <p>模型文件共约 74 MB</p>
            </>}
          {data.download.target==='speakers'&&data.download.state==='failed'&&<p>{data.download.message}</p>}
        </div>}
        {data.undo && <div className="voice-wrap">
          <button type="button" className="ui-button" disabled={locked} onClick={() => void run(() => backend_call('voiceprints.undo', {revision}))}>撤销上次更新</button>
          <p>撤销不影响已保存的会议记录。</p>
        </div>}
        <section>
          <div className="voice-library-head">
            <strong>已保存的声纹 · {data.people.length} 人</strong>
            <button type="button" className="ui-button accent" disabled={locked || !!addDisabled}
              aria-label="添加声纹" onClick={() => { stop(); setError(''); setSaved(''); setAdding(true); }}>
              <span aria-hidden="true">＋ </span>添加声纹
            </button>
          </div>
          {addDisabled ? <p>{addDisabled}</p> : !data.people.length &&
            <p>可从历史会议中选择发言、导入录音或使用麦克风录制。</p>}
          {data.people.map(p=><details key={p.id} className="voice-box">
            <summary className="voice-summary">
              <span className="voice-summary-name">{p.name}</span>
              <span className="voice-summary-meta">{Object.entries(tierLabels).map(([tier, label]) =>
                label + ' ' + p.samples.filter(sample => sample.tier === tier).length).join(' · ')}</span>
            </summary>
            {p.samples.map((x,i)=><p key={i}>{tierLabels[x.tier] ?? x.tier}　{x.seconds.toFixed(1)} 秒　{x.score.toFixed(1)} 分　{x.tier==='候选'?'验证进度 '+x.support+'/2 场':''}{x.corrected?' · 来自手动修改':''}</p>)}
            <div className="voice-wrap"><input aria-label="新姓名" className="ui-input" value={names[p.id]??p.name} onChange={e=>setNames({...names,[p.id]:e.currentTarget.value})}/>
              <button type="button" className="ui-button" disabled={locked||!names[p.id]?.trim()||names[p.id]===p.name} onClick={()=>void run(()=>backend_call('voiceprints.rename',{revision,person:p.id,name:names[p.id]}))}>改名</button>
              <button type="button" className="ui-button" disabled={locked} onClick={() => {
                if (remove !== p.id) { setRemove(p.id); return; }
                setRemove('');
                void run(() => backend_call('voiceprints.forget', {revision, person:p.id}));
              }}>{remove===p.id?'确认删除声纹':'删除声纹'}</button>
            </div>
            {remove === p.id && <p>删除后，后续会议不再自动匹配「{p.name}」。已有会议记录保持不变。</p>}
          </details>)}
        </section>
      </>)}
    </div>
    {adding && data && <AddVoiceDialog library={data} playing={playingId} listen={listen} stop={stop}
      close={() => {
        stop();
        setAdding(false);
        void refresh().catch(e => setError(String(e)));
      }}
      saved={name => {
        setAdding(false);
        setSaved('已保存「' + name + '」的声纹。');
        void refresh().catch(() => setError('声纹已保存，请重新打开声纹库查看。'));
      }} />}
    {discard && <Modal role="alertdialog" title="放弃未保存的修改？"
      description="尚未保存的姓名和片段选择将丢失。已保存的声纹不受影响。"
      onClose={() => setDiscard(undefined)} footer={<>
        <button type="button" data-modal-focus className="ui-button accent" onClick={() => setDiscard(undefined)}>继续编辑</button>
        <button type="button" className="ui-button" onClick={() => {
          setDiscard(undefined);
          if (discard === 'restart') restart(); else close();
        }}>{discard === 'restart' ? '放弃并重新识别' : '放弃并关闭'}</button>
      </>} />}
  </Modal>;
}
