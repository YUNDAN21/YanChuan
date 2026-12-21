import { lazy, memo, Suspense, useEffect, useRef, useState, useSyncExternalStore } from 'react';
const Caption = lazy(() => import('./Caption'));
const MarkdownBody = lazy(() => import('./Markdown').then(module => ({ default: module.Markdown })));
import { afterPaint, dragWindow, resizeWindow, windowAction, isTauri, windowLabel, listen } from './bridge';
import { time } from './model';
import {
  app_exit, backend_call as call, captions_close, captions_open, captions_status, captions_visibility, publishCaption, recording_open, set_theme,
  startup_stage, verification_report,
} from './protocol/client';
import type { AudioSource, TranscriptEntry, SummaryEntry, CaptionVisibility, Language, MeetingItem, StartupInfo } from './protocol/types';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { prepareExit } from './state/exit';
import { DesktopState } from './state/desktop';
import { actionState, clearActionError, notify, run } from './state/actions';
import { listenForCaptionClose } from './state/captionClose';
import { createViewState, describeView, type MainView } from './state/view';
import { displayDate, duration, fileSummary, meetingGroups } from './state/projections';
import { SettingsView, ProfilesView } from './features/settings';
import { ChatView } from './features/chat';
import { SummarySchedule, MeetingToolbarActions, HistoryMeetingActions, TranscriptActions, SummaryActions, ExportWarning, NotesSidebar } from './features/notes-export';
import { IconButton } from './ui/IconButton';
import { InfoBar } from './ui/InfoBar';
import { Modal } from './ui/Modal';

const TRANSCRIPT_BLOCK_SIZE = 16;

// Keep every article mounted for cross-block selections. Only changed blocks
// need React reconciliation when an immutable entry array gains a tail.
const TranscriptBlock = memo(function TranscriptBlock({ block }: { block: TranscriptEntry[] }) {
  return <div className="transcript-block">
    {block.map(entry => <article className="transcript" key={entry.id}>
      <time title={time(entry.start_seconds) + ' — ' + time(entry.end_seconds)}>{time(entry.start_seconds)}</time>
      <p>{entry.text}</p>
    </article>)}
  </div>;
}, (prev, next) => prev.block.length === next.block.length && prev.block.every((item, i) => item === next.block[i]));

const TranscriptHistory = memo(function TranscriptHistory({ entries }: { entries: TranscriptEntry[] }) {
  const blocks = [];
  for (let i = 0; i < entries.length; i += TRANSCRIPT_BLOCK_SIZE) {
    blocks.push(<TranscriptBlock key={entries[i].id} block={entries.slice(i, i + TRANSCRIPT_BLOCK_SIZE)} />);
  }
  return blocks;
});

const SummaryRow = memo(function SummaryRow({ summary, fail }: { summary: SummaryEntry; fail: DesktopState['fail'] }) {
  return <article className="summary">
    <time>{time(summary.start_seconds)} — {time(summary.end_seconds)}</time>
    <Markdown text={summary.text} onError={fail} />
  </article>;
});

function Markdown(props: { text: string; onError?: (error: unknown) => void }) {
  return <Suspense fallback={<p className="muted">正在显示内容…</p>}><MarkdownBody {...props} /></Suspense>;
}
function Icon({ glyph }: { glyph: string }) { return <i className="ui-glyph" aria-hidden="true">{glyph}</i>; }
function Brand() { return <span className="brand-mark" aria-hidden="true"><b /><b /><b /></span>; }
function Empty({ glyph, title, children }: { glyph: string; title: string; children?: React.ReactNode }) {
  return <div className="empty"><Icon glyph={glyph} /><strong>{title}</strong><p>{children}</p></div>;
}
function useElapsedClock(started?: number) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (started === undefined) return;
    const tick = () => setNow(Date.now());
    tick();
    const timer = setInterval(tick, 1000);
    return () => clearInterval(timer);
  }, [started]);
  return now;
}
function WindowTitle({ view, preparation, onError }: {
  view: MainView; preparation?: { text: string; started: number }; onError: (error: unknown) => void;
}) {
  const now = useElapsedClock(preparation?.started);
  const { detail, windowTitle } = describeView(view, preparation, now);
  useEffect(() => {
    document.title = windowTitle;
    if (isTauri) void getCurrentWindow().setTitle(windowTitle).catch(onError);
  }, [windowTitle, onError]);
  return <span>{detail}</span>;
}
function RecordingPill({ startedAt }: { startedAt?: string }) {
  const started = startedAt ? Date.parse(startedAt) : undefined;
  const now = useElapsedClock(started);
  return <span className="recording-pill"><b className="dot live" />录制中 {time(started === undefined ? 0 : (now - started) / 1000)}</span>;
}
export function Main({ startup, desktop, initialView = 'meeting' }: {
  startup: StartupInfo; desktop?: DesktopState; initialView?: MainView;
}) {
  const [state] = useState(() => desktop ?? new DesktopState(startup.theme));
  const model = useSyncExternalStore(state.subscribe, state.snapshot, state.snapshot);
  const { busy, notice, error: actionError } = useSyncExternalStore(actionState.subscribe, actionState.snapshot, actionState.snapshot);
  const [source, setSource] = useState<AudioSource>('both'), [language, setLanguage] = useState<Language>('auto');
  const [navigation] = useState(() => createViewState(initialView));
  const view = useSyncExternalStore(navigation.subscribe, navigation.snapshot, navigation.snapshot);
  const question = useSyncExternalStore(navigation.subscribe, navigation.question, navigation.question);
  const [exitStatus, setExitStatus] = useState<string | null>(null);
  const [sendingQuestion, setSendingQuestion] = useState(false);
  const [tab, setTab] = useState('transcript'), [search, setSearch] = useState('');
  const [deleting, setDeleting] = useState<MeetingItem | null>(null), [menu, setMenu] = useState<string | null>(null);
  const [renaming, setRenaming] = useState(false), [title, setTitle] = useState(''), [pendingTitle, setPendingTitle] = useState('');
  const { title: viewTitle, backLabel, settingsSelected } = describeView(view);
  const [following, setFollowing] = useState(true), [maximized, setMaximized] = useState(false);
  const transcriptScroll = useRef<HTMLDivElement>(null), summaryScroll = useRef<HTMLDivElement>(null);
  const followTranscript = useRef(true), followSummary = useRef(true), verification = useRef(false);
  const transcriptFollowFrame = useRef<number | null>(null);
  const transcriptPointer = useRef<{ id: number; type: string } | null>(null);
  const activated = useRef<Promise<void>>(undefined), meetingsStage = useRef<Promise<void>>(undefined), reported = useRef(false), renameCommit = useRef(false);
  const meeting = model.meeting, entries = meeting?.entries ?? [], summaries = meeting?.summaries ?? [];
  const commonActions = { meeting, connected: model.connected, busy };
  const error = actionError || model.error;
  const clearError = () => { clearActionError(); state.clearError(); };
  const live = model.active && model.mode !== 'captions';
  const importing = model.active && model.mode === 'file';
  const recording = model.active && model.mode === 'meeting' && model.state === 'recording';
  const locked = !model.connected || model.active || busy || !!deleting;
  const groups = meetingGroups(model.meetings, search, meeting?.directory ?? '', model.active && model.mode === 'meeting', new Date(), importing);
  const currentItem = model.meetings.find(item => item.directory.toLowerCase() === meeting?.directory.toLowerCase());
  const span = meeting?.metadata.file_progress ? '' : duration(meeting?.metadata.started_at, meeting?.metadata.ended_at ?? currentItem?.ended_at);
  const beginRename = () => { setTitle(meeting?.metadata.title ?? pendingTitle); setRenaming(true); };
  useEffect(() => {
    if (!isTauri) return;
    const current = getCurrentWindow();
    const update = () => { void current.isMaximized().then(setMaximized).catch(state.fail); };
    update(); const stop = current.onResized(update);
    return () => { void stop.then(unlisten => unlisten()); };
  }, [state]);
  useEffect(() => {
    if (!isTauri) return;
    const stop = listen('exit-requested', () => {
      setExitStatus('');
      void prepareExit(app_exit).catch(error => setExitStatus(String(error) || '保存失败，请重试。'));
    });
    void stop.catch(state.fail);
    return () => { void stop.then(unlisten => unlisten(), state.fail); };
  }, [state]);
  useEffect(() => listenForCaptionClose(() => { void run(captions_close); }), []);
  useEffect(() => {
    if (view === 'chat' && model.connected) void state.refreshChat().catch(state.fail);
  }, [view, model.connected, state]);
  function showView(next: MainView) {
    if (renaming) void rename();
    navigation.show(next);
  }
  function cancelTranscriptFollow() {
    if (transcriptFollowFrame.current === null) return;
    cancelAnimationFrame(transcriptFollowFrame.current);
    transcriptFollowFrame.current = null;
  }
  function updateTranscriptFollow(pane: HTMLDivElement) {
    followTranscript.current = pane.scrollHeight - pane.clientHeight - pane.scrollTop < 40;
    setFollowing(followTranscript.current);
  }
  async function rename() {
    if (!renaming || renameCommit.current) return;
    renameCommit.current = true;
    const value = title.trim();
    try {
      if (!meeting) setPendingTitle(value);
      else if (value && value !== meeting.metadata.title) await run(() => state.rename(value, meeting.metadata.id));
    } finally { renameCommit.current = false; setRenaming(false); }
  }
  async function resumeFile() {
    const committed = meeting?.metadata.file_progress?.committed_chunks;
    if (!meeting || committed == null || actionState.snapshot().busy) return;
    await run(async () => {
      clearError();
      const file = await recording_open();
      if (file) await call('session.start', { mode: 'file', file,
        resume: { meeting_id: meeting.metadata.id, committed_chunks: committed } });
    });
  }
  async function start(file?: string) {
    clearError();
    await call('session.start', { mode: file ? 'file' : 'meeting', title: file ? file.split(/[\\/]/).pop()!.replace(/\.[^.]+$/, '') : pendingTitle, file: file ?? null, selection: { source, language, ...model.selectedDevices } });
    if (!file) setPendingTitle('');
  }
  useEffect(() => {
    activated.current = afterPaint().then(async () => { await startup_stage({ name: 'window_activated' }); });
    void activated.current.catch(state.fail);
    void state.start().catch(async error => {
      state.fail(error);
      if (startup.verify_startup || startup.verify_exit || startup.verify_pcm || startup.scene) {
        await verification_report({ value: { success: false, error: '本地后端初始化失败', silent: true, device_opened: false } });
        await app_exit();
      }
    });
    return () => state.dispose();
  }, [state, startup]);
  useEffect(() => {
    if (!model.meetingsReady || verification.current) return;
    verification.current = true;
    meetingsStage.current = (async () => {
      await activated.current; await afterPaint();
      await startup_stage({ name: 'meetings_ready' });
    })();
    void meetingsStage.current.catch(state.fail);
  }, [model.meetingsReady, state]);
  useEffect(() => {
    if (!model.connectionReady || (!model.meetingsReady && !model.meetingsError) || reported.current || !(startup.verify_startup || startup.verify_exit || startup.verify_pcm || startup.scene)) return;
    reported.current = true;
    void (async () => {
      if (model.meetingsError) throw new Error('会议列表读取失败');
      await meetingsStage.current;
      if (startup.verify_pcm) { const { verifyPcm } = await import('./verification'); await verifyPcm(state, startup.verify_pcm); return; }
      if (startup.scene) { const { openScene } = await import('./verification'); await openScene(state, startup.scene); return; }
      await verification_report({ value: { success: model.connected, mode: startup.verify_startup ? 'startup' : 'exit', connected: model.connected, meetings: model.meetings.length, state: model.state, silent: true, device_opened: false } });
      await app_exit();
    })().catch(async error => {
      state.fail(error);
      await verification_report({ value: { success: false, error: '启动场景验证失败', silent: true, device_opened: false } });
      await app_exit();
    });
  }, [model.connectionReady, model.meetingsReady, model.meetingsError, model.connected, model.meetings.length, model.state, startup, state]);
  useEffect(() => {
    const mode = model.configuration.appearance;
    document.documentElement.dataset.theme = mode;
    void set_theme({ mode }).catch(state.fail);
  }, [model.configuration.appearance, state]);
  const { appearance, captions: captionSettings, api_profiles: profiles } = model.configuration;
  const { active, connected, mode, status, session_id, audio_source, captions, pending,
    translation_units, translations, translation_state, selectedDevices } = model;
  const phase = model.state, backendError = model.error || model.captureWarnings?.join(' ') || '';
  const [captionWindow, setCaptionWindow] = useState<CaptionVisibility>();
  const captionRevision = useRef(0);
  useEffect(() => {
    let alive = true, stop: (() => void) | undefined;
    const accept = (next: CaptionVisibility) => {
      if (alive) setCaptionWindow(old => old && old.epoch >= next.epoch ? old : next);
    };
    void (async () => {
      stop = await listen<CaptionVisibility>('caption-visibility', accept);
      if (!alive) { stop(); return; }
      accept(await captions_visibility());
    })().catch(state.fail);
    return () => { alive = false; stop?.(); };
  }, [state]);
  useEffect(() => { void captions_status({ status }).catch(state.fail); }, [status, state]);
  useEffect(() => {
    if (!captionWindow?.visible) return;
    captionRevision.current = Math.max(captionRevision.current, captionWindow.revision) + 1;
    const value = {
      captionEpoch: captionWindow.epoch, captionRevision: captionRevision.current,
      state: phase, active, connected, mode, status, error: backendError, session_id, audio_source,
      captions, pending, translation_units, translations, translation_state,
      configuration: {
        appearance,
        captions: { enabled: captionSettings.enabled, display_mode: captionSettings.display_mode,
          target_language: captionSettings.target_language, api_profile_id: captionSettings.api_profile_id },
      },
      translationProfiles: profiles.filter(profile => !['codex', 'agy'].includes(profile.connection))
        .map(({ id, name }) => ({ id, name })),
      selection: { source, language, ...selectedDevices },
    };
    void publishCaption(value).catch(state.fail);
  }, [captionWindow, phase, active, connected, mode, status, backendError, session_id, audio_source, captions, pending,
    translation_units, translations, translation_state, appearance, captionSettings, profiles, selectedDevices,
    source, language, state]);
  useEffect(() => { if (model.active && model.audio_source.source) setSource(model.audio_source.requested_source ?? model.audio_source.source); }, [model.audio_source.source, model.audio_source.requested_source, model.active]);
  useEffect(() => { followTranscript.current = followSummary.current = true; setFollowing(true); setRenaming(false); }, [meeting?.metadata.id]);
  useEffect(() => {
    const pane = transcriptScroll.current;
    if (!pane) return;
    // A native selection can end outside the pane. Leave pointer capture to the browser.
    let anchor: { node: Node; offset: number } | undefined;
    const preserveAnchor = () => {
      if (transcriptPointer.current?.type !== 'mouse') return;
      const selection = document.getSelection();
      if (!selection?.anchorNode || !pane.contains(selection.anchorNode) || !pane.contains(selection.focusNode)) return;
      const { anchorNode, anchorOffset } = selection;
      if (!selection.isCollapsed) {
        anchor ??= { node: anchorNode, offset: anchorOffset };
      } else if (anchor && pane.contains(anchor.node) && (anchor.node !== anchorNode || anchor.offset !== anchorOffset)) {
        // Blink can move the collapsed caret past the original anchor during reverse autoscroll.
        selection.setBaseAndExtent(anchor.node, anchor.offset, anchorNode, anchorOffset);
      }
    };
    const finish = (event: PointerEvent | FocusEvent) => {
      if (transcriptPointer.current === null || ('pointerId' in event && event.pointerId !== transcriptPointer.current.id)) return;
      anchor = undefined;
      transcriptPointer.current = null;
      updateTranscriptFollow(pane);
    };
    document.addEventListener('selectionchange', preserveAnchor);
    addEventListener('pointerup', finish, true);
    addEventListener('pointercancel', finish, true);
    addEventListener('blur', finish);
    return () => {
      transcriptPointer.current = null;
      document.removeEventListener('selectionchange', preserveAnchor);
      removeEventListener('pointerup', finish, true);
      removeEventListener('pointercancel', finish, true);
      removeEventListener('blur', finish);
    };
  }, [meeting?.metadata.id, view]);
  useEffect(() => {
    const pane = transcriptScroll.current;
    if (!pane || !entries.length || !followTranscript.current) return;
    if (transcriptPointer.current !== null) {
      updateTranscriptFollow(pane);
      return;
    }
    pane.scrollTop = pane.scrollHeight;
    // Blocks near the viewport expand after the first scroll.
    transcriptFollowFrame.current = requestAnimationFrame(() => {
      transcriptFollowFrame.current = requestAnimationFrame(() => {
        pane.scrollTop = pane.scrollHeight;
        transcriptFollowFrame.current = null;
      });
    });
    return cancelTranscriptFollow;
  }, [entries.length, meeting?.metadata.id, view, tab]);
  useEffect(() => { if (followSummary.current && summaryScroll.current) summaryScroll.current.scrollTop = summaryScroll.current.scrollHeight; }, [summaries.length, view, tab]);
  const toggleTheme = () => run(async () => {
    const mode = model.configuration.appearance === 'dark' ? 'light' : 'dark';
    await call('appearance.set', { mode });
    state.patch({ configuration: { ...state.value.configuration, appearance: mode } });
  });
  const fileStatus = !model.active && meeting ? fileSummary(meeting.metadata) : '';
  const partialFile = fileStatus && meeting?.metadata.status !== 'ended';
  const resumable = meeting?.metadata.file_progress?.committed_chunks != null && !meeting.metadata.file_progress.eof;
  const liveText = importing ? (model.state === 'draining' ? model.status : '正在转写文件…') : model.pending?.text ?? '正在聆听…';
  let meta = model.status;
  if (model.connected && meeting) {
    const started = displayDate(meeting.metadata.started_at);
    const date = Number.isFinite(started.getTime()) ? (started.getUTCFullYear() !== new Date().getFullYear() ? started.getUTCFullYear() + ' 年 ' : '') + (started.getUTCMonth() + 1) + ' 月 ' + started.getUTCDate() + ' 日 ' + started.toISOString().slice(11, 16) : '';
    const interrupted = meeting.metadata.status === 'recording' && !meeting.metadata.ended_at && !currentItem?.ended_at;
    const savedStatus = interrupted ? '记录未正常结束，请核对已保存内容' : model.state === 'error' ? model.status : '本地识别，已自动保存';
    meta = fileStatus || [date, recording ? '本地识别，自动保存' : model.active ? model.status : [span ? '时长 ' + span : '', savedStatus].filter(Boolean).join(' · ')].filter(Boolean).join(' · ');
  }
  const startLabel = !model.active ? '开始录制' : model.mode === 'captions' ? '字幕运行中' : model.mode === 'file' ? '停止转写' : '结束会议';
  return <div className="shell" onClick={() => menu && setMenu(null)}>
    <div className="titlebar">
      <div className="brand" onMouseDown={event => { if (event.button === 0) void (event.detail === 2 ? windowAction('toggleMaximize') : dragWindow()).catch(state.fail); }}><Brand /><strong>言川</strong><WindowTitle view={view} preparation={model.preparation} onError={state.fail} /></div>
      <div className="window-buttons"><button className="ui-button" aria-label="最小化" title="最小化" onClick={() => void windowAction('minimize').catch(state.fail)}><Icon glyph="" /></button><button className="ui-button" aria-label={maximized ? '还原' : '最大化'} title={maximized ? '还原' : '最大化'} onClick={() => void windowAction('toggleMaximize').catch(state.fail)}><Icon glyph={maximized ? '' : ''} /></button><button className="ui-button window-close" aria-label="关闭" title="关闭" onClick={() => void windowAction('close').catch(state.fail)}><Icon glyph="" /></button></div>
    </div>
    <aside className="shell-sidebar">
      <button className="ui-button nav" title="打开置顶的实时字幕窗" disabled={!model.connected} onClick={() => void run(() => captions_open())}><Icon glyph="" />实时字幕</button>
      <button className="ui-button nav" title="导入 MP3、M4A、AAC、WAV、FLAC 等录音，也可提取 MP4、MOV 中的音频。Opus、OGG、WebM 等需要本机 FFmpeg。" disabled={!model.connected || model.active || busy} onClick={() => void run(async () => { if (!isTauri) { notify('开发预览不打开本地文件'); return; } const file = await recording_open(); if (file) { showView('meeting'); await start(file); } })}><Icon glyph="" />导入录音</button>
      <hr className="shell-divider" /><div className="search-wrap"><input className="ui-input search" placeholder="搜索会议" aria-label="搜索会议" value={search} onChange={event => setSearch(event.target.value)} /><Icon glyph="" /></div>
      <div className="meeting-list" aria-label="历史会议">
        {model.meetingsError && <p className="empty-history" role="alert">无法读取会议列表。<button className="ui-button" disabled={!model.connected || busy} onClick={() => void run(() => state.refreshMeetings())}>重试</button></p>}
        {groups.map(group => <section key={group.key}><small>{group.key}</small>{group.rows.map(item => <div key={item.directory} className={'meeting-row ' + (item.current ? 'selected' : '') + (locked && !item.current ? ' locked' : '')} onContextMenu={event => { event.preventDefault(); setMenu(item.directory); }}>
        <button className="ui-button meeting-open" aria-current={item.current ? 'page' : undefined} title={item.file_progress ? item.title + ' · ' + item.detail : item.title} onClick={() => { showView('meeting'); if (!item.current) { if (model.active) notify(importing ? '文件转写进行中，结束后再切换会议' : '录音进行中，结束后再切换会议'); else if (!locked) void run(() => state.open(item)); } }}><span>{item.title}</span><small className={item.live ? 'recording-text' : ''}>{item.live && <b className="dot live" />}{item.detail}</small></button>
        <button className="ui-button more" title="更多操作" aria-label={item.title + '，更多操作'} onClick={event => { event.stopPropagation(); setMenu(menu === item.directory ? null : item.directory); }}><Icon glyph="" /></button>
        {menu === item.directory && <div className="meeting-menu" onClick={event => event.stopPropagation()}><button className="ui-button" disabled={!model.connected || busy || (!item.current && model.active)} onClick={() => { setMenu(null); void run(async () => { if (!await state.open(item)) return; showView('meeting'); setTitle(state.value.meeting?.metadata.title ?? ''); setRenaming(true); }); }}><Icon glyph="" />重命名</button><HistoryMeetingActions item={item} current={item.current} connected={model.connected} locked={locked}
          closeMenu={() => setMenu(null)} openMeeting={() => state.open(item)} /><hr className="shell-divider" /><button className="ui-button danger-text" disabled={locked} onClick={() => { setMenu(null); setDeleting(item); }}><Icon glyph="" />删除会议…</button></div>}
      </div>)}</section>)}{model.meetingsReady && !groups.length && <p className="empty-history">{model.meetings.length ? '没有匹配的会议' : '还没有会议记录'}</p>}</div>
      <NotesSidebar meetingId={meeting?.metadata.id ?? null} connected={model.connected} busy={busy}
        reconnect={!model.connected || model.needsRefresh ? () => state.connect() : undefined} />
      <div className="sidebar-footer"><button className={'ui-button nav settings-toggle ' + (settingsSelected ? 'selected' : '')} aria-pressed={settingsSelected} title="设置" onClick={() => { if (renaming) void rename(); navigation.toggleSettings(); }}><Icon glyph="" />设置</button>{(!model.connected || model.needsRefresh) && <button className="ui-button" title="重新连接后端" aria-label="重新连接后端" disabled={busy} onClick={() => void run(() => state.connect())}><Icon glyph="" /></button>}<button className="ui-button" title={model.configuration.appearance === 'dark' ? '切换浅色模式' : '切换深色模式'} disabled={!model.connected || busy} onClick={() => void toggleTheme()}><Icon glyph={model.configuration.appearance === 'dark' ? '' : ''} /></button></div>
    </aside>
    <main className="main-workspace">
      <div className="heading">
        {backLabel && <IconButton className="back" label={backLabel} glyph="" onClick={navigation.back} />}
        <div className="title-area">{renaming && view === 'meeting' ? <input className="ui-input title-edit" autoFocus aria-label="会议名称" placeholder="会议名称" value={title} onFocus={event => event.target.select()} onChange={event => setTitle(event.target.value)} onBlur={() => void rename()} onKeyDown={event => { if (event.key === 'Enter') void rename(); if (event.key === 'Escape') { renameCommit.current = true; setRenaming(false); queueMicrotask(() => { renameCommit.current = false; }); } }} /> : <h1 className="shell-heading"><span>{view === 'meeting' ? meeting?.metadata.title || pendingTitle || '新会议' : viewTitle}</span>{view === 'meeting' && <button className="ui-button" title="重命名会议" disabled={!model.connected || busy} onClick={beginRename}><Icon glyph="" /></button>}</h1>}
          {(view === 'chat' || view === 'meeting') && <p className="meta" title={view === 'meeting' ? meta : undefined}>{recording && view === 'meeting' && <RecordingPill startedAt={meeting?.metadata.started_at} />}{view === 'chat' ? meeting ? meeting.metadata.title + ' · 回答时按需查阅完整原文' : '打开或开始一场会议后即可提问' : meta}</p>}
        </div>
        {view === 'meeting' && <button className="ui-button" title="就这场会议提问，回答时按需查阅完整原文" onClick={() => showView('chat')}><Icon glyph="" />会议问答</button>}
        {view === 'meeting' && <SummarySchedule configuration={model.configuration} connected={model.connected} busy={busy} />}
        {model.active && model.mode === 'file' && model.state !== 'draining' && <button className="ui-button" disabled={!model.connected} title="取消文件任务，保留已处理的内容" onClick={() => void run(() => call('session.stop', { session_id: model.session_id, cancel: true }))}>取消任务</button>}
        <button className={live ? 'ui-button stop' : 'ui-button accent'} disabled={!model.connected || (!model.active && busy) || model.active && (model.mode === 'captions' || model.mode === 'file' && model.state === 'draining')} onClick={() => void run(() => model.active ? call('session.stop', { session_id: model.session_id }) : start())}><Icon glyph={model.active ? '' : ''} />{startLabel}</button>
      </div>
      {view === 'meeting' && <div className="toolbar"><label>音源<select className="ui-select" aria-label="音源" value={source} disabled={!model.connected || model.sourceSending || model.active && (model.mode !== 'meeting' || model.state !== 'recording' || model.audio_source.switching)} onChange={event => { const value = event.target.value as AudioSource; if (model.active) void run(() => state.setSource(value)); else setSource(value); }}><option value="both">系统 + 麦克风</option><option value="system">系统声音</option><option value="microphone">麦克风</option></select></label><label>语言<select className="ui-select" aria-label="语言" value={language} disabled={model.active} onChange={event => setLanguage(event.target.value as Language)}><option value="auto">自动语言</option><option value="zh">中文</option><option value="ja">日本語</option><option value="en">English</option></select></label><span className="source-hint">{model.audio_source.switching ? '正在切换音源…' : model.active && model.mode === 'meeting' && model.state === 'recording' ? '录音中可直接切换音源' : ''}</span><MeetingToolbarActions {...commonActions} /></div>}
      {view === 'meeting' && partialFile && <InfoBar severity="warning" action={resumable &&
          <button className="ui-button accent" disabled={!model.connected || busy} onClick={() => void resumeFile()}>继续转写</button>}>
          {resumable ? '请选择未改动的原文件，从已保存位置继续。' : '缺少可用断点，已保留原记录。'}重新导入会从头转写，另存为新会议。
        </InfoBar>}
      {error && <InfoBar onDismiss={clearError}>{error}</InfoBar>}
      {model.captureWarnings?.some(message => message !== error) && <InfoBar severity="warning" onDismiss={() => state.patch({ captureWarnings: [] })}>{model.captureWarnings.filter(message => message !== error).join(' ')}</InfoBar>}
      {view === 'meeting' && <ExportWarning meetingId={meeting?.metadata.id} error={meeting?.export_error ?? ''} connected={model.connected} busy={busy} />}
      {view === 'settings' && <SettingsView configuration={model.configuration} connected={model.connected} active={model.active} version={startup.version}
        busy={busy} devices={model.devices} selectedDevices={model.selectedDevices}
        onSelectDevice={(kind, id) => state.selectDevice(kind, id)}
        onReconnect={() => void run(() => state.connect())}
        onRefreshDevices={state.refreshDevices} onManageProfiles={() => showView('profiles')} />}
      {view === 'profiles' && <ProfilesView configuration={model.configuration} connected={model.connected} onBack={navigation.back} />}
      {view === 'meeting' ? <><div className="compact-tabs" role="tablist" aria-label="会议内容">{[['transcript', '会议转写'], ['summary', 'AI 总结']].map(([id, text]) => <button className="ui-button" key={id} role="tab" aria-selected={tab === id} onClick={() => setTab(id)}>{text}</button>)}</div>
      <div className={'workspace tab-' + tab}>
        <section className="card transcript-card">
          <header><strong>会议转写</strong><small>{entries.length ? entries.length + ' 段' + (live ? ' · ' + (following ? '跟随最新' : '已暂停跟随') : '') : ''}</small><TranscriptActions {...commonActions} /></header>
          <div className="transcript-hit-area">
            <div ref={transcriptScroll} className="card-content transcript-content"
              onWheel={cancelTranscriptFollow} onPointerDown={event => {
                cancelTranscriptFollow();
                if (event.isPrimary && event.button === 0) transcriptPointer.current = { id: event.pointerId, type: event.pointerType };
              }} onScroll={event => {
                if (transcriptFollowFrame.current === null) updateTranscriptFollow(event.currentTarget);
              }}>
              <TranscriptHistory key={meeting?.metadata.id} entries={entries} />
              {!entries.length && <Empty glyph="" title={!live ? '还没有转写内容' : model.state === 'preparing' ? '正在准备识别…' : liveText}>{live ? '识别出的句子会逐条出现在这里。' : '点击右上角「开始录制」，或从左侧导入录音。识别出的句子会逐条出现在这里。'}</Empty>}
            </div>
          </div>
          {(live || entries.length > 0) && <footer>{live && !importing && <span className="live-badge">实时</span>}<span>{live ? liveText : span ? '本次转写已结束 · 共 ' + span : '共 ' + entries.length + ' 段'}</span></footer>}
        </section>
        <section className="card summary-card">
          <header><strong>AI 总结</strong><small>{summaries.length ? summaries.length + ' 次' : ''}</small><SummaryActions {...commonActions} summaryBusy={model.summary_busy} onSummaryState={state.setSummaryState} /></header>
          <div ref={summaryScroll} className="card-content summary-content" onScroll={event => {
            const node = event.currentTarget;
            followSummary.current = node.scrollHeight - node.clientHeight - node.scrollTop < 40;
          }}>
            {summaries.map(summary => <SummaryRow key={meeting?.metadata.id + ':' + summary.id} summary={summary} fail={state.fail} />)}
            {!summaries.length && <Empty glyph="" title="AI 总结会出现在这里">{model.configuration.automatic_summary ? `录制或导入后，每 ${model.configuration.interval_minutes ?? 5} 分钟自动总结新增内容；也可以点「立即总结」。` : '自动总结已关闭，有转写内容后可点「立即总结」。'}</Empty>}
          </div>
          <footer>{model.summary_busy && <span className="spinner" />}<span>{model.summary_state}</span></footer>
        </section>
      </div></> : view === 'chat' && <ChatView meeting={meeting} configuration={model.configuration}
        connected={model.connected} messages={model.chat} activity={model.chat_activity} context={model.chat_context} preview={model.chat_preview}
        question={question} setQuestion={navigation.setQuestion} sendingQuestion={sendingQuestion} setSendingQuestion={setSendingQuestion} />}
    </main>
    {exitStatus !== null && <Modal title={exitStatus ? '尚未退出' : '正在保存并退出…'} role="alertdialog"
      onClose={() => { if (exitStatus) setExitStatus(null); }}
      description={exitStatus || '正在确认笔记和转写的保存状态。'}
      footer={exitStatus && <>
        {(!model.connected || model.needsRefresh) && <button className="ui-button" disabled={busy}
          onClick={() => void run(async () => { await state.connect(); setExitStatus(null); })}>重新连接后端</button>}
        <button className="ui-button" onClick={() => setExitStatus(null)}>返回</button>
      </>} />}
    {deleting && <Modal title="删除会议？" role="alertdialog" className="delete-modal"
      description={<>“{deleting.title}”的转写、AI 总结、问答记录和导出文件将永久删除。</>}
      onClose={() => { if (!busy) setDeleting(null); }}
      footer={<>
        <button className="ui-button danger" disabled={busy} onClick={() => void run(async () => { await state.delete(deleting); setDeleting(null); })}>删除</button>
        <button className="ui-button" data-modal-focus disabled={busy} onClick={() => setDeleting(null)}>取消</button>
      </>} />}
    {!maximized && (['North', 'NorthEast', 'East', 'SouthEast', 'South', 'SouthWest', 'West', 'NorthWest'] as const).map(edge => <div key={edge} className={'resize-edge edge-' + edge} onPointerDown={event => { if (event.button === 0) void resizeWindow(edge).catch(state.fail); }} />)}
    {notice && <div className="notice" role="status"><Icon glyph="" />{notice}</div>}
  </div>;
}
export default function App({ startup }: { startup: StartupInfo }) {
  if (windowLabel() === 'captions') return <Suspense fallback={null}><Caption startup={startup} /></Suspense>;
  const initialView = import.meta.env.DEV && !isTauri && new URLSearchParams(location.search).has('chat') ? 'chat' : 'meeting';
  return <Main startup={startup} initialView={initialView} />;
}
