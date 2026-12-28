import { lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type SetStateAction } from 'react';
import { createPortal } from 'react-dom';
const Caption = lazy(() => import('./Caption'));
const MarkdownBody = lazy(() => import('./Markdown').then(module => ({ default: module.Markdown })));
import { afterPaint, dragWindow, resizeWindow, windowAction, isTauri, windowLabel, listen } from './bridge';
import { time } from './model';
import {
  app_exit, hide_to_tray, backend_call as call, captions_close, captions_open, captions_status, captions_visibility, publishCaption, recording_open, set_theme,
  startup_stage, verification_report,
} from './protocol/client';
import type { AudioSource, TranscriptEntry, SummaryEntry, CaptionVisibility, Language, MeetingItem, Speakers, StartupInfo, MeetingData } from './protocol/types';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { prepareExit, stopForExit } from './state/exit';
import { readRecordingPreferences, saveRecordingPreferences } from './state/recordingPreferences';
import { DesktopState } from './state/desktop';
import { actionState, clearActionError, notify, run } from './state/actions';
import { listenForCaptionClose } from './state/captionClose';
import { computeMenuPosition, createViewState, describeView, type MainView, type MenuAnchorRect } from './state/view';
import { captionTail, latestPublisher, displayDate, duration, fileSummary, meetingGroups } from './state/projections';
import { RecordingRetention } from './features/settings/RecordingRetention';
import { AboutDialog, UpdateNotice } from './features/settings/AboutPage';
import { useAppUpdates } from './features/settings/useAppUpdates';
import { SettingsView, ProfilesView } from './features/settings';
import { ChatView } from './features/chat';
import { SummarySchedule, MeetingToolbarActions, HistoryMeetingActions, TranscriptActions, SummaryActions, ExportWarning, NotesSidebar } from './features/notes-export';
import { IconButton } from './ui/IconButton';
import { InfoBar } from './ui/InfoBar';
import { Modal } from './ui/Modal';
import { RecordingPlayer, type PlayerControl } from './features/playback/RecordingPlayer';
import { findEntryForTime } from './features/playback/timestamp';
import { collectSpeakerFilters, filterTranscriptEntries, shouldCaptureSearchShortcut, splitHighlightSegments, stepMatchIndex } from './features/playback/transcriptSearch';
import { Flyout } from './ui/Flyout';
import { useModelStatus } from './features/settings/useModelStatus';
import { TaskProgress, DownloadProgress } from './ui/TaskProgress';
import { VoicePanel } from './features/speakers/VoicePanel';
import { SpeakerBindings, SpeakerSetup } from './features/speakers/SpeakerDialogs';
import { continuesSpeaker, participantLabel, speakerLabel, speakerPalette, speakerStyle, unassigned } from './features/speakers/speakers';

import { CorrectionDialog, SelectionAction } from './features/corrections/CorrectionDialog';
import { hasEdits, type TextTarget } from './features/corrections/selection';

const TRANSCRIPT_BLOCK_SIZE = 16;

// Keep every article mounted for cross-block selections. Only changed blocks
// need React reconciliation when an immutable entry array gains a tail.
interface TranscriptProps {
  seek?: (seconds: number) => void;
  speakers?: Speakers; edit: (entryId: number, rect: DOMRect) => void;
  meetingId: string; edits?: MeetingData['edits']; inspect: (target: TextTarget) => void;
  highlightQuery?: string;
  entryMatchOffsets?: ReadonlyMap<number, number>;
  activeMatchEntryId?: number;
  activeMatchGlobalIndex?: number;
}
const TranscriptBlock = memo(function TranscriptBlock({
  block, previous, speakers, palette, edit, meetingId, edits, inspect, seek,
  highlightQuery, entryMatchOffsets, activeMatchEntryId, activeMatchGlobalIndex,
}: TranscriptProps & { block: TranscriptEntry[]; previous?: number; palette: ReadonlyMap<string, number> }) {
  return <div className="transcript-block">
    {block.map((entry, index) => {
      const continued = continuesSpeaker(speakers, index ? block[index - 1].id : previous, entry.id);
      const style = speakers && speakerStyle(speakers, entry.id, palette);
      const edited = !!edits?.[entry.id]?.changed;
      const hasSpeaker = Boolean(speakers && speakers.turns[entry.id] !== undefined);
      const baseOffset = highlightQuery ? entryMatchOffsets?.get(entry.id) : undefined;
      const renderedText = highlightQuery
        ? splitHighlightSegments(entry.text, highlightQuery).map((segment, segIndex) => {
          if (segment.matchIndex < 0) return segment.text;
          const globalIndex = baseOffset !== undefined ? baseOffset + segment.matchIndex : undefined;
          const isCurrent = globalIndex !== undefined && globalIndex === activeMatchGlobalIndex;
          return <mark key={segIndex} className="transcript-mark"
            data-match-index={globalIndex} data-active={isCurrent ? 'true' : undefined}>{segment.text}</mark>;
        })
        : entry.text;
      const changeText = () => inspect({ meetingId, entry, start: 0, end: 0, revision: edits?.[entry.id]?.revision ?? 0 });
      return <article className="transcript"  data-continued={continued || undefined} data-edited={edited || undefined}
        data-search-current={activeMatchEntryId === entry.id ? 'true' : undefined} key={entry.id}>
        <div className="transcript-meta">
          <button type="button" className="correction-time" data-edited={edited}
            title={seek ? '定位到录音 ' + time(entry.start_seconds) : edits ? '修改本段转写' : '选词加入词库'}
            aria-label={(seek ? '定位录音，第 ' : edits ? '修改转写，第 ' : '从本段加词，第 ') + entry.id + ' 段，' + time(entry.start_seconds)}
            onClick={seek ? () => seek(entry.start_seconds) : changeText}>
            <time>{time(entry.start_seconds)}</time>
          </button>
          {hasSpeaker && <button type="button" className="ui-button speaker-label"
            data-unknown={unassigned(speakers, entry.id)} data-tone={style?.tone}
            data-mode={style?.mode} aria-haspopup="dialog"
            title={continued ? speakerLabel(speakers, entry.id) + ' · 更改本句发言人或修改姓名' : '更改本句发言人或修改姓名'}
            aria-label={continued ? speakerLabel(speakers, entry.id) + '，继续发言，点击更改发言人' : undefined}
            onClick={event => edit(entry.id, event.currentTarget.getBoundingClientRect())}>{continued && <span aria-hidden="true" className="continue-arrow">↳</span>}<span className="speaker-full">{speakerLabel(speakers, entry.id)}</span></button>}
          <button type="button" className="ui-button edit-transcript" data-edited={edited} onClick={changeText}
            title={edits ? '修改转写、调整分段或撤销更正' : '选词加入词库'}>{edited ? '已修改' : edits ? '修改' : '加词'}</button>
        </div>
        <p className="transcript-body"><span data-entry-text={entry.id}
          role={seek ? 'button' : undefined} tabIndex={seek ? 0 : undefined}
          title={seek ? '定位到录音 ' + time(entry.start_seconds) : undefined}
          onClick={seek ? event => {
            if (event.detail <= 1 && window.getSelection()?.isCollapsed !== false) seek(entry.start_seconds);
          } : undefined}
          onKeyDown={seek ? event => {
            if (event.key === 'Enter' || event.key === ' ') {
              event.preventDefault();
              seek(entry.start_seconds);
            }
          } : undefined}>{renderedText}</span></p>
      </article>;
    })}
  </div>;
}, (prev, next) => prev.previous === next.previous && prev.seek === next.seek && prev.edit === next.edit && prev.inspect === next.inspect && prev.meetingId === next.meetingId &&
  prev.highlightQuery === next.highlightQuery &&
  (!next.highlightQuery || (
    prev.block.every(item => prev.entryMatchOffsets?.get(item.id) === next.entryMatchOffsets?.get(item.id)) &&
    ((prev.activeMatchEntryId === next.activeMatchEntryId && prev.activeMatchGlobalIndex === next.activeMatchGlobalIndex) ||
      !prev.block.some(item => item.id === prev.activeMatchEntryId || item.id === next.activeMatchEntryId))
  )) &&
  prev.palette.size === next.palette.size && [...prev.palette].every(([name, tone]) => next.palette.get(name) === tone) &&
  !!prev.edits === !!next.edits && prev.block.length === next.block.length && prev.block.every((item, i) =>
  item === next.block[i] &&
  continuesSpeaker(prev.speakers, i ? prev.block[i - 1].id : prev.previous, item.id) ===
    continuesSpeaker(next.speakers, i ? next.block[i - 1].id : next.previous, item.id) &&
  prev.edits?.[item.id]?.revision === next.edits?.[item.id]?.revision &&
  speakerLabel(prev.speakers, item.id) === speakerLabel(next.speakers, item.id) &&
  unassigned(prev.speakers, item.id) === unassigned(next.speakers, item.id) &&
  prev.speakers?.settings.overrides[item.id] === next.speakers?.settings.overrides[item.id]));

const TranscriptHistory = memo(function TranscriptHistory({ entries, ...options }: TranscriptProps & { entries: TranscriptEntry[] }) {
  const palette = speakerPalette(options.speakers);
  const blocks = [];
  for (let i = 0; i < entries.length; i += TRANSCRIPT_BLOCK_SIZE) {
    blocks.push(<TranscriptBlock previous={entries[i - 1]?.id} palette={palette} key={entries[i].id} {...options} block={entries.slice(i, i + TRANSCRIPT_BLOCK_SIZE)} />);
  }
  return blocks;
});

const SummaryRow = memo(function SummaryRow({ summary, fail, onSeekTime }: {
  summary: SummaryEntry; fail: DesktopState['fail']; onSeekTime?: (seconds: number) => void;
}) {
  return <article className="summary">
    <time>{time(summary.start_seconds)} — {time(summary.end_seconds)}</time>
    <Markdown text={summary.text} onError={fail} onSeekTime={onSeekTime} />
  </article>;
});

function Markdown(props: { text: string; onError?: (error: unknown) => void; onSeekTime?: (seconds: number) => void }) {
  return <Suspense fallback={<p className="muted">正在显示内容…</p>}><MarkdownBody {...props} /></Suspense>;
}
interface HistoryMenuState {
  item: MeetingItem;
  current: boolean;
  anchor: MenuAnchorRect;
  trigger?: HTMLElement | null;
}
function HistoryMenu({ menu, connected, busy, active, locked, onClose, onRename, onDelete, openMeeting }: {
  menu: HistoryMenuState;
  connected: boolean;
  busy: boolean;
  active: boolean;
  locked: boolean;
  onClose: (restoreFocus?: boolean) => void;
  onRename: () => void;
  onDelete: () => void;
  openMeeting: () => Promise<boolean>;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const [placement, setPlacement] = useState<'bottom' | 'top'>('bottom');
  useLayoutEffect(() => {
    const node = panel.current;
    if (!node) return;
    const place = () => {
      const rect = node.getBoundingClientRect();
      const pos = computeMenuPosition(
        menu.anchor,
        { width: rect.width || 196, height: rect.height || 168 },
        { width: window.innerWidth, height: window.innerHeight },
      );
      node.style.left = pos.left + 'px';
      node.style.top = pos.top + 'px';
      node.style.maxHeight = pos.maxHeight + 'px';
      setPlacement(pos.placement);
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(node);
    const closeOnResize = () => onClose(false);
    window.addEventListener('resize', closeOnResize);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', closeOnResize);
    };
  }, [menu.anchor, onClose]);
  useEffect(() => {
    panel.current?.focus();
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (panel.current?.contains(target)) return;
      if (menu.trigger && target && menu.trigger.contains(target)) return;
      onClose(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        onClose(true);
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
    };
  }, [menu.trigger, onClose]);

  const content = <div ref={panel} className="meeting-menu" role="menu" tabIndex={-1}
    data-placement={placement} aria-label={menu.item.title + '，更多操作'}
    onClick={event => event.stopPropagation()}
    onKeyDown={event => {
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
      const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
      if (!items.length) return;
      event.preventDefault();
      const currentIndex = items.indexOf(document.activeElement as HTMLButtonElement);
      const nextIndex = event.key === 'ArrowDown'
        ? (currentIndex + 1) % items.length
        : (currentIndex <= 0 ? items.length - 1 : currentIndex - 1);
      items[nextIndex].focus();
    }}>
    <button type="button" className="ui-button" role="menuitem" disabled={!connected || busy || (!menu.current && active)} onClick={onRename}><Icon glyph="" />重命名</button>
    <HistoryMeetingActions item={menu.item} current={menu.current} connected={connected} locked={locked}
      closeMenu={() => onClose(false)} openMeeting={openMeeting} />
    <hr className="shell-divider" />
    <button type="button" className="ui-button danger-text" role="menuitem" disabled={locked} onClick={onDelete}><Icon glyph="" />删除会议…</button>
  </div>;
  return typeof document === 'undefined' ? content : createPortal(content, document.body);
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
  const [preferences] = useState(readRecordingPreferences);
  const [source, setSource] = useState<AudioSource>(preferences.source), [language, setLanguage] = useState<Language>(preferences.language);
  const [playbackPositions] = useState(() => new Map<string, number>());
  const [started, setStarted] = useState<{ id: string; file: boolean }>();
  useEffect(() => {
    if (!model.active || (model.mode === 'meeting' && model.state === 'recording' && !model.audio_source.switching)) {
      saveRecordingPreferences({ source, language });
    }
  }, [source, language, model.active, model.mode, model.state, model.audio_source.switching]);
  const [navigation] = useState(() => createViewState(initialView));
  const updates = useAppUpdates(startup.version,
    !(startup.verify_startup || startup.verify_exit || startup.verify_pcm || startup.scene));
  const [participants, setParticipants] = useState<string[] | undefined>(() => preferences.identify ? [] : undefined);
  const [voicePanel, setVoicePanel] = useState<'meeting' | 'library' | null>(null);
  const [drawer, setDrawer] = useState(false);
  const drawerToggle = useRef<HTMLButtonElement>(null);
  const [speakerEntry, setSpeakerEntry] = useState<number | null>(null);
  const speakerAnchor = useRef<DOMRect | undefined>(undefined);
  useEffect(() => {
    if (!drawer) return;
    const wide = window.matchMedia('(width > 1196px)');
    const collapse = () => { if (wide.matches) setDrawer(false); };
    collapse();
    wide.addEventListener('change', collapse);
    return () => wide.removeEventListener('change', collapse);
  }, [drawer]);
  const editSpeaker = useCallback((id: number, rect: DOMRect) => {
    speakerAnchor.current = rect;
    setSpeakerEntry(id);
  }, []);
  const [voiceEnabled, setVoiceEnabled] = useState<boolean>();
  useEffect(() => {
    setVoiceEnabled(undefined);
    if (!participants || voicePanel || !model.connected || !model.speakersAvailable || !model.connectionReady) return;
    let disposed = false;
    void call('voiceprints.list').then(value => {
      if (!disposed) setVoiceEnabled(value.enabled && !value.ready ? undefined : value.enabled);
    }).catch(() => {}); // Unknown status must never promise anonymity.
    return () => { disposed = true; };
  }, [participants, voicePanel, model.connected, model.speakersAvailable, model.connectionReady]);
  const [recordingSettings, setRecordingSettings] = useState(false);
  const [setupSpeakers, setSetupSpeakers] = useState(false);
  useEffect(() => { if (model.active) { setSetupSpeakers(false); setRecordingSettings(false); } }, [model.active]);
  const [correction, setCorrection] = useState<TextTarget>();
  const view = useSyncExternalStore(navigation.subscribe, navigation.snapshot, navigation.snapshot);
  const meeting = model.meeting, summaries = meeting?.summaries ?? [];
  // A long window can produce two turns with a remote interjection in between.
  const entries = useMemo(() => {
    const rows = meeting?.entries ?? [];
    return rows.some((e, i) => i > 0 && e.start_seconds < rows[i - 1].start_seconds)
      ? [...rows].sort((a, b) => a.start_seconds - b.start_seconds || a.id - b.id) : rows;
  }, [meeting?.entries]);
  const currentMeetingId = meeting?.metadata.id ?? null;
  const question = useSyncExternalStore(
    navigation.subscribe,
    () => navigation.question(currentMeetingId),
    () => navigation.question(currentMeetingId),
  );
  const { download, missing, refresh: refreshModels } = useModelStatus(model.connected && model.connectionReady);
  const [modelsRequest, setModelsRequest] = useState(0);
  const openModels = () => { setModelsRequest(n => n + 1); showView('settings'); };
  useEffect(() => { if (view !== 'settings') setModelsRequest(0); }, [view]);
  const [exitPrompt, setExitPrompt] = useState<{session: string | null; task: string; action: string}>();
  const exitGuard = useRef(false);
  const downloading = download?.state === 'downloading';
  const [exitStatus, setExitStatus] = useState<string | null>(null);
  const [sendingByMeeting, setSendingByMeeting] = useState<Record<string, number>>({});
  const sendingQuestion = Boolean(currentMeetingId && sendingByMeeting[currentMeetingId]);
  const [tab, setTab] = useState('transcript'), [search, setSearch] = useState('');
  const [deleting, setDeleting] = useState<MeetingItem | null>(null), [menu, setMenu] = useState<HistoryMenuState | null>(null);
  const [renaming, setRenaming] = useState(false), [title, setTitle] = useState(''), [pendingTitle, setPendingTitle] = useState('');
  const { title: viewTitle, backLabel, settingsSelected } = describeView(view);
  const [following, setFollowing] = useState(true), [maximized, setMaximized] = useState(false);
  const [transcriptSearchOpen, setTranscriptSearchOpen] = useState(false);
  const [transcriptQuery, setTranscriptQuery] = useState('');
  const [speakerFilter, setSpeakerFilter] = useState('');
  const [activeMatchIndex, setActiveMatchIndex] = useState(0);
  const transcriptSearchInput = useRef<HTMLInputElement>(null);
  const [pendingJump, setPendingJump] = useState<{ meetingId: string; seconds: number; entryId?: number; nonce: number } | null>(null);
  const [highlightedJump, setHighlightedJump] = useState<{ meetingId: string; entryId: number; nonce: number } | null>(null);
  const jumpNonce = useRef(0);
  const transcriptScroll = useRef<HTMLDivElement>(null), summaryScroll = useRef<HTMLDivElement>(null);
  const followTranscript = useRef(true), followSummary = useRef(true), verification = useRef(false);
  const transcriptFollowFrame = useRef<number | null>(null);
  const transcriptPointer = useRef<{ id: number; type: string } | null>(null);
  const activated = useRef<Promise<void>>(undefined), meetingsStage = useRef<Promise<void>>(undefined), reported = useRef(false), renameCommit = useRef(false);
  const player = useRef<PlayerControl>(null);
  const seek = useCallback((seconds: number) => player.current?.seek(seconds), []);
  const closeMenu = useCallback((restoreFocus = false) => {
    setMenu(current => {
      if (restoreFocus && current?.trigger && current.trigger.isConnected) {
        queueMicrotask(() => current.trigger?.focus());
      }
      return null;
    });
  }, []);
  const setQuestionForCurrentMeeting = useCallback((update: SetStateAction<string>) => {
    navigation.setQuestion(update, currentMeetingId);
  }, [navigation, currentMeetingId]);
  const setSendingForCurrentMeeting = useCallback((sending: boolean) => {
    if (!currentMeetingId) return;
    setSendingByMeeting(prev => {
      const count = prev[currentMeetingId] ?? 0;
      const nextCount = sending ? count + 1 : Math.max(0, count - 1);
      if (nextCount === count) return prev;
      const next = { ...prev };
      if (nextCount > 0) next[currentMeetingId] = nextCount;
      else delete next[currentMeetingId];
      return next;
    });
  }, [currentMeetingId]);
  const canPlay = model.connected && !model.active && model.playbackAvailable && meeting &&
    (meeting.recording_path || (meeting.metadata.file_progress && (meeting.metadata.file_progress.eof || entries.length > 0)));
  const canSeekTranscript = Boolean(meeting && (entries.length > 0 || canPlay));
  const speakerFilters = useMemo(() => collectSpeakerFilters(entries, meeting?.speakers), [entries, meeting?.speakers]);
  const effectiveSpeakerFilter = speakerFilter && speakerFilters.some(item => item.key === speakerFilter) ? speakerFilter : '';
  const searchResult = useMemo(
    () => filterTranscriptEntries(entries, meeting?.speakers, transcriptQuery, effectiveSpeakerFilter),
    [entries, meeting?.speakers, transcriptQuery, effectiveSpeakerFilter],
  );
  const isFilteringTranscript = Boolean(searchResult.activeQuery || effectiveSpeakerFilter);
  const displayedEntries = isFilteringTranscript ? searchResult.entries : entries;
  const matchCount = searchResult.matches.length;
  const currentMatchIndex = matchCount > 0 ? Math.min(activeMatchIndex, matchCount - 1) : -1;
  const activeMatch = currentMatchIndex >= 0 ? searchResult.matches[currentMatchIndex] : undefined;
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
  async function finishExit(confirmed?: {session: string | null}) {
    if (exitGuard.current) return;
    exitGuard.current = true;
    setExitPrompt(undefined);
    setExitStatus('');
    try {
      await prepareExit(async () => {
        if (confirmed) await stopForExit(confirmed.session, state.snapshot, state.subscribe,
          session_id => call('session.stop', { session_id }));
        if (state.value.active) throw new Error('任务仍在进行，请重新确认退出。');
        await app_exit();
      });
    } catch (failure) {
      setExitStatus(String(failure) || '保存失败，请重试。');
      exitGuard.current = false;
    }
  }
  const requestExit = useRef<() => void>(() => {});
  requestExit.current = () => {
    if (exitGuard.current) return;
    const current = state.value;
    const task = current.active
      ? current.mode === 'meeting' ? '正在录制会议' : current.mode === 'file' ? '正在转写文件' : '正在显示实时字幕'
      : downloading ? '正在下载模型' : current.voiceProgress?.busy ? '正在识别发言人' : '';
    if (!task) { void finishExit(); return; }
    setExitStatus(null);
    setExitPrompt({ session: current.active ? current.session_id : null, task,
      action: current.active && current.mode === 'meeting' ? '结束录制并退出' : '停止任务并退出' });
  };
  useEffect(() => {
    if (!isTauri) return;
    const stop = listen('exit-requested', () => requestExit.current());
    void stop.then(() => startup_stage({name:'editor_ready'})).catch(state.fail);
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
  function scrollToLatest() {
    const pane = transcriptScroll.current;
    if (!pane) return;
    cancelTranscriptFollow();
    followTranscript.current = true;
    setFollowing(true);
    pane.scrollTop = pane.scrollHeight;
    transcriptFollowFrame.current = requestAnimationFrame(() => {
      transcriptFollowFrame.current = requestAnimationFrame(() => {
        if (followTranscript.current && transcriptScroll.current) {
          transcriptScroll.current.scrollTop = transcriptScroll.current.scrollHeight;
        }
        transcriptFollowFrame.current = null;
      });
    });
  }
  function clearTranscriptSearch() {
    setTranscriptQuery('');
    setSpeakerFilter('');
    setActiveMatchIndex(0);
    requestAnimationFrame(() => transcriptSearchInput.current?.focus());
  }
  function closeTranscriptSearch() {
    setTranscriptSearchOpen(false);
    setTranscriptQuery('');
    setSpeakerFilter('');
    setActiveMatchIndex(0);
  }
  const handleSeekTime = useCallback((seconds: number) => {
    if (!meeting || !Number.isFinite(seconds)) return;
    const targetMeetingId = meeting.metadata.id;
    const clamped = Math.max(0, seconds);
    const targetEntry = findEntryForTime(entries, clamped);
    cancelTranscriptFollow();
    followTranscript.current = false;
    setFollowing(false);
    if (targetEntry && (transcriptQuery.trim() || effectiveSpeakerFilter)) {
      const visible = filterTranscriptEntries([targetEntry], meeting.speakers, transcriptQuery, effectiveSpeakerFilter).entries.length > 0;
      if (!visible) {
        setTranscriptQuery('');
        setSpeakerFilter('');
        setActiveMatchIndex(0);
      }
    }
    navigation.show('meeting');
    setTab('transcript');
    setPendingJump({ meetingId: targetMeetingId, seconds: clamped, entryId: targetEntry?.id, nonce: ++jumpNonce.current });
  }, [meeting, entries, transcriptQuery, effectiveSpeakerFilter, navigation]);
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
    if (startup.supports_file_resume === false || !meeting || committed == null || actionState.snapshot().busy) return;
    await run(async () => {
      clearError();
      const file = await recording_open();
      if (file) await call('session.start', { mode: 'file', file,
        resume: { meeting_id: meeting.metadata.id, committed_chunks: committed } });
    });
  }
  async function start(file?: string) {
    clearError();

    if (downloading && download.target === 'recognition') throw new Error('正在下载识别模型，请等待下载完成。');
    if (!file && (model.selectedDevices.system_id || model.selectedDevices.microphone_id)) {
      await state.refreshDevices();
      if (state.value.selectedDevices.system_id !== model.selectedDevices.system_id ||
          state.value.selectedDevices.microphone_id !== model.selectedDevices.microphone_id) {
        throw new Error('音频设备已变更，请确认当前设备后再开始录制。');
      }
    }
    const result = await call('session.start', { mode: file ? 'file' : 'meeting', ...(model.speakersAvailable && participants && { participants }), title: file ? file.split(/[\\/]/).pop()!.replace(/\.[^.]+$/, '') : pendingTitle, file: file ?? null, selection: { source, language, ...state.value.selectedDevices } }).catch(error => { void refreshModels(); throw error; });
    setStarted({ id: result.session_id, file: !!file });
  }
  useEffect(() => {
    if (!started || (started.id !== model.session_id && started.id !== model.finishedSession)) return;
    if (model.state === 'error') { setStarted(undefined); return; }
    if (model.state !== 'recording' && model.finishedSession !== started.id) return;
    setParticipants(previous => previous === undefined ? undefined : []);
    if (!started.file) setPendingTitle('');
    setStarted(undefined);
  }, [started, model.session_id, model.finishedSession, model.state]);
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
  const [sendCaption] = useState(() => latestPublisher(publishCaption, state.fail));
  useEffect(() => {
    let alive = true, stop: (() => void) | undefined;
    const accept = (next: CaptionVisibility) => {
      if (alive) setCaptionWindow(old => old && (old.epoch > next.epoch || (old.epoch === next.epoch && (old.view ?? 0) >= (next.view ?? 0))) ? old : next);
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
      ...captionTail({ captions, translation_units, translations }, captionWindow.history),
      captionView: captionWindow.view ?? 0, captionCount: captions.length, pending, translation_state,
      configuration: {
        appearance,
        captions: { enabled: captionSettings.enabled, display_mode: captionSettings.display_mode,
          target_language: captionSettings.target_language, api_profile_id: captionSettings.api_profile_id },
      },
      translationProfiles: profiles.filter(profile => !['codex', 'agy'].includes(profile.connection))
        .map(({ id, name }) => ({ id, name })),
      selection: { source, language, ...selectedDevices },
    };
    void sendCaption(value);
  }, [captionWindow, phase, active, connected, mode, status, backendError, session_id, audio_source, captions, pending,
    translation_units, translations, translation_state, appearance, captionSettings, profiles, selectedDevices,
    source, language, state]);
  useEffect(() => { if (model.active && model.mode === 'meeting' && model.audio_source.source) setSource(model.audio_source.requested_source ?? model.audio_source.source); }, [model.audio_source.source, model.audio_source.requested_source, model.active, model.mode]);
  useEffect(() => {
    followTranscript.current = followSummary.current = true;
    setFollowing(true);
    setRenaming(false);
    setSpeakerEntry(null);
    setCorrection(undefined);
    setTranscriptSearchOpen(false);
    setTranscriptQuery('');
    setSpeakerFilter('');
    setActiveMatchIndex(0);
    setPendingJump(null);
    setHighlightedJump(null);
  }, [meeting?.metadata.id]);
  useEffect(() => {
    if (menu && !model.meetings.some(item => item.directory === menu.item.directory)) setMenu(null);
  }, [menu, model.meetings]);
  useEffect(() => {
    if (!drawer && menu && window.matchMedia('(max-width: 1196px)').matches) setMenu(null);
  }, [drawer, menu]);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const activeElement = document.activeElement as HTMLElement | null;
      const tag = activeElement?.tagName ?? '';
      const isEditableTarget = Boolean(
        activeElement && (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || activeElement.isContentEditable),
      );
      const hasOpenModal = Boolean(
        deleting || exitPrompt || exitStatus !== null || correction || setupSpeakers || voicePanel || speakerEntry !== null ||
        document.querySelector('[aria-modal="true"]'),
      );
      if (!shouldCaptureSearchShortcut({
        view,
        ctrlOrMeta: event.ctrlKey || event.metaKey,
        altKey: event.altKey,
        shiftKey: event.shiftKey,
        key: event.key,
        defaultPrevented: event.defaultPrevented,
        hasOpenModal,
        drawerOpen: drawer,
        isEditableTarget,
        isTranscriptSearchInput: activeElement === transcriptSearchInput.current,
      })) return;
      event.preventDefault();
      setTab('transcript');
      setTranscriptSearchOpen(true);
      requestAnimationFrame(() => {
        transcriptSearchInput.current?.focus();
        transcriptSearchInput.current?.select();
      });
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [view, drawer, deleting, exitStatus, exitPrompt, correction, setupSpeakers, voicePanel, speakerEntry]);
  useEffect(() => {
    if (!isFilteringTranscript) return;
    cancelTranscriptFollow();
    followTranscript.current = false;
    setFollowing(false);
  }, [isFilteringTranscript]);
  useEffect(() => {
    if (!searchResult.activeQuery || !activeMatch || view !== 'meeting' || tab !== 'transcript') return;
    const locate = () => {
      const pane = transcriptScroll.current;
      if (!pane) return;
      const mark = pane.querySelector<HTMLElement>(`mark[data-match-index="${currentMatchIndex}"]`);
      const target = mark ?? pane.querySelector<HTMLElement>(`[data-entry-text="${activeMatch.entryId}"]`)?.closest('article');
      target?.scrollIntoView({ block: 'center' });
    };
    locate();
    const frame = requestAnimationFrame(locate);
    return () => cancelAnimationFrame(frame);
  }, [searchResult.activeQuery, activeMatch?.entryId, activeMatch?.start, currentMatchIndex, view, tab]);
  useEffect(() => {
    if (!pendingJump) return;
    if (meeting?.metadata.id !== pendingJump.meetingId) {
      setPendingJump(null);
      return;
    }
    if (view !== 'meeting' || tab !== 'transcript') return;
    const jump = pendingJump;
    setPendingJump(null);
    if (canPlay) player.current?.seek(jump.seconds);
    if (jump.entryId === undefined) return;
    setHighlightedJump({ meetingId: jump.meetingId, entryId: jump.entryId, nonce: jump.nonce });
    const locate = () => {
      const row = transcriptScroll.current?.querySelector(`[data-entry-text="${jump.entryId}"]`)?.closest('article');
      row?.scrollIntoView({ block: 'center' });
    };
    locate();
    const frame = requestAnimationFrame(locate);
    return () => cancelAnimationFrame(frame);
  }, [pendingJump, meeting?.metadata.id, view, tab, canPlay]);
  useEffect(() => {
    if (!highlightedJump || highlightedJump.meetingId !== meeting?.metadata.id || view !== 'meeting' || tab !== 'transcript') return;
    const row = transcriptScroll.current?.querySelector(`[data-entry-text="${highlightedJump.entryId}"]`)?.closest('article') as HTMLElement | null;
    if (!row) return;
    row.removeAttribute('data-jump-highlight');
    void row.offsetWidth;
    row.setAttribute('data-jump-highlight', 'true');
    const timer = window.setTimeout(() => {
      row.removeAttribute('data-jump-highlight');
      setHighlightedJump(current => current?.nonce === highlightedJump.nonce ? null : current);
    }, 2200);
    return () => {
      window.clearTimeout(timer);
      row.removeAttribute('data-jump-highlight');
    };
  }, [highlightedJump, meeting?.metadata.id, view, tab]);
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
    if (!pane || !entries.length || !followTranscript.current || isFilteringTranscript) return;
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
  }, [entries.length, meeting?.metadata.id, view, tab, isFilteringTranscript]);
  useEffect(() => { if (followSummary.current && summaryScroll.current) summaryScroll.current.scrollTop = summaryScroll.current.scrollHeight; }, [summaries.length, view, tab]);
  const toggleTheme = () => run(async () => {
    const mode = model.configuration.appearance === 'dark' ? 'light' : 'dark';
    await call('appearance.set', { mode });
    state.patch({ configuration: { ...state.value.configuration, appearance: mode } });
  });
  const fileStatus = !model.active && meeting ? fileSummary(meeting.metadata) : '';
  const partialFile = fileStatus && meeting?.metadata.status !== 'ended';
  const hasCheckpoint = meeting?.metadata.file_progress?.committed_chunks != null && !meeting.metadata.file_progress.eof;
  const liveText = importing ? (model.state === 'draining' ? model.status : '正在转写文件…') : model.pending?.text ?? '正在聆听…';
  let meta = model.status;
  if (model.connected && meeting) {
    const started = displayDate(meeting.metadata.started_at);
    const date = Number.isFinite(started.getTime()) ? (started.getUTCFullYear() !== new Date().getFullYear() ? started.getUTCFullYear() + ' 年 ' : '') + (started.getUTCMonth() + 1) + ' 月 ' + started.getUTCDate() + ' 日 ' + started.toISOString().slice(11, 16) : '';
    const interrupted = !model.active && !meeting.metadata.file_progress && ['interrupted', 'recording', 'preparing', 'error'].includes(meeting.metadata.status);
    const savedStatus = interrupted ? '记录未正常结束，请核对已保存内容' : model.state === 'error' ? model.status : '本地识别，已自动保存';
    meta = fileStatus || [date, recording ? '本地识别，自动保存' : model.active ? model.status : [span ? '时长 ' + span : '', savedStatus].filter(Boolean).join(' · ')].filter(Boolean).join(' · ');
  }
  const recordingOptions = (closeOptions?: () => void) => <>
        <label>音源<select className="ui-select" aria-label="音源" value={source} disabled={!model.connected || model.sourceSending || model.active && (model.mode !== 'meeting' || model.state !== 'recording' || model.audio_source.switching)} onChange={event => { const value = event.target.value as AudioSource; if (model.active) void run(() => state.setSource(value)); else setSource(value); }}><option value="both">系统 + 麦克风</option><option value="system">系统声音</option><option value="microphone">麦克风</option></select></label><label>语言<select className="ui-select" aria-label="语言" value={language} disabled={model.active} onChange={event => setLanguage(event.target.value as Language)}><option value="auto">自动检测</option><option value="zh">中文</option><option value="ja">日本語</option><option value="en">English</option></select></label>
        {!model.active && participants !== undefined && <button type="button" className="ui-button speaker-setup" aria-pressed={participants.length > 0}
          disabled={locked || !model.speakersAvailable} title={model.speakersAvailable ? participantLabel(participants, voiceEnabled) + '。设置下一场会议的参会人名单'  : "当前版本不支持区分发言人，请切换到新版识别服务。"} onClick={() => { closeOptions?.(); setSetupSpeakers(true); }}>
          <Icon glyph="" />{participants.length ? '参会人 · ' + participants.length : '参会人'}</button>}
  </>;
  const reviewing = !!meeting && !model.active && view === 'meeting';
  const startLabel = !model.active ? '开始录制' : model.mode === 'captions' ? '字幕运行中' : model.mode === 'file' ? '暂停并保留进度' : '结束会议';
  const progress = model.voiceProgress?.meeting_id === meeting?.metadata.id ? model.voiceProgress : undefined;
  const canReview = !!(meeting?.speakers || meeting?.recording_path || meeting?.metadata.file_progress) && !model.active;
  return <div className="shell" data-drawer={drawer}
    onKeyDown={event => {
      if (drawer && event.key === 'Escape' && !event.defaultPrevented) {
        setDrawer(false); drawerToggle.current?.focus();
      }
    }}>
    <div className="titlebar">
      <button ref={drawerToggle} type="button" className="ui-button drawer-toggle" aria-label="会议导航"
        aria-controls="meeting-navigation" aria-expanded={drawer} onClick={() => setDrawer(!drawer)}><Icon glyph="&#xE700;" /></button>
      <div className="brand" onMouseDown={event => { if (event.button === 0) void (event.detail === 2 ? windowAction('toggleMaximize') : dragWindow()).catch(state.fail); }}><Brand /><strong>言川</strong><WindowTitle view={view} preparation={model.preparation} onError={state.fail} /></div>
      <div className="window-buttons"><button className="ui-button" aria-label="最小化" title="最小化" onClick={() => void windowAction('minimize').catch(state.fail)}><Icon glyph="" /></button><button className="ui-button" aria-label={maximized ? '还原' : '最大化'} title={maximized ? '还原' : '最大化'} onClick={() => void windowAction('toggleMaximize').catch(state.fail)}><Icon glyph={maximized ? '' : ''} /></button><button className="ui-button window-close" aria-label="关闭" title="关闭" onClick={() => void windowAction('close').catch(state.fail)}><Icon glyph="" /></button></div>
    </div>
    {drawer && <div className="drawer-shade" onClick={() => { setDrawer(false); drawerToggle.current?.focus(); }} />}
    <aside className="shell-sidebar" id="meeting-navigation" onClick={event => {
      if ((event.target as Element).closest('.meeting-open, .settings-toggle, button.nav:not(.more)')) setDrawer(false);
    }}>
      <button className="ui-button nav" title="打开置顶的实时字幕窗" disabled={!model.connected} onClick={() => void run(() => captions_open())}><Icon glyph="" />实时字幕</button>
      <button className="ui-button nav" title="导入 MP3、M4A、AAC、WAV、FLAC 等录音，也可提取 MP4、MOV 中的音频。Opus、OGG、WebM 等需要本机 FFmpeg。" disabled={!model.connected || model.active || busy} onClick={() => void run(async () => { if (!isTauri) { notify('开发预览不打开本地文件'); return; } const file = await recording_open(); if (file) { showView('meeting'); await start(file); } })}><Icon glyph="" />导入录音</button>
      <hr className="shell-divider" /><div className="search-wrap"><input className="ui-input search" placeholder="搜索会议" aria-label="搜索会议" value={search} onChange={event => setSearch(event.target.value)} /><Icon glyph="" /></div>
      <div className="meeting-list" aria-label="历史会议" onScroll={() => { if (menu) closeMenu(false); }}>
        {model.meetingsError && <p className="empty-history" role="alert">无法读取会议列表。<button className="ui-button" disabled={!model.connected || busy} onClick={() => void run(() => state.refreshMeetings())}>重试</button></p>}
        {groups.map(group => <section key={group.key}><small>{group.key}</small>{group.rows.map(item => <div key={item.directory} className={'meeting-row ' + (item.current ? 'selected' : '') + (locked && !item.current ? ' locked' : '')} onContextMenu={event => {
          event.preventDefault();
          setMenu({ item, current: item.current, anchor: { left: event.clientX, right: event.clientX, top: event.clientY, bottom: event.clientY } });
        }}>
        <button className="ui-button meeting-open" aria-current={item.current ? 'page' : undefined} title={item.file_progress ? item.title + ' · ' + item.detail : item.title} onClick={() => { showView('meeting'); if (!item.current) { if (model.active) notify(importing ? '文件转写进行中，结束后再切换会议' : '录音进行中，结束后再切换会议'); else if (!locked) void run(() => state.open(item)); } }}><span>{item.title}</span><small className={item.live ? 'recording-text' : ''}>{item.live && <b className="dot live" />}{item.detail}</small></button>
        <button type="button" className="ui-button more" title="更多操作" aria-label={item.title + '，更多操作'}
          aria-haspopup="menu" aria-expanded={menu?.item.directory === item.directory}
          onClick={event => {
            event.stopPropagation();
            if (menu?.item.directory === item.directory) {
              closeMenu(false);
              return;
            }
            const rect = event.currentTarget.getBoundingClientRect();
            setMenu({
              item,
              current: item.current,
              anchor: { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom },
              trigger: event.currentTarget,
            });
          }}><Icon glyph="" /></button>
      </div>)}</section>)}{model.meetingsReady && !groups.length && <p className="empty-history">{model.meetings.length ? '没有匹配的会议' : '还没有会议记录'}</p>}</div>
      <NotesSidebar meetingId={meeting?.metadata.id ?? null} connected={model.connected && model.connectionReady} busy={busy}
        reconnect={!model.connected || model.needsRefresh ? () => state.connect() : undefined} />
      <div className="sidebar-footer"><button className={'ui-button nav settings-toggle ' + (settingsSelected ? 'selected' : '')} aria-pressed={settingsSelected} title="设置" onClick={() => { if (renaming) void rename(); navigation.toggleSettings(); }}><Icon glyph="" />设置</button>{(!model.connected || model.needsRefresh) && <button className="ui-button" title="重新连接" aria-label="重新连接" disabled={busy} onClick={() => void run(() => state.connect())}><Icon glyph="" /></button>}<button className="ui-button" title={model.configuration.appearance === 'dark' ? '切换浅色模式' : '切换深色模式'} disabled={!model.connected || busy} onClick={() => void toggleTheme()}><Icon glyph={model.configuration.appearance === 'dark' ? '' : ''} /></button></div>
    </aside>
    <main className="main-workspace" inert={drawer || undefined}>
      <div className="heading" data-reviewing={reviewing || undefined}>
        {backLabel && <IconButton className="back" label={backLabel} glyph="" onClick={navigation.back} />}
        <div className="title-area">{renaming && view === 'meeting' ? <input className="ui-input title-edit" autoFocus aria-label="会议名称" placeholder="会议名称" value={title} onFocus={event => event.target.select()} onChange={event => setTitle(event.target.value)} onBlur={() => void rename()} onKeyDown={event => { if (event.key === 'Enter') void rename(); if (event.key === 'Escape') { renameCommit.current = true; setRenaming(false); queueMicrotask(() => { renameCommit.current = false; }); } }} /> : <h1 className="shell-heading"><span title={view === 'meeting' ? meeting?.metadata.title || pendingTitle : viewTitle}>{view === 'meeting' ? meeting?.metadata.title || pendingTitle || '新会议' : viewTitle}</span>{view === 'meeting' && <button className="ui-button" title="重命名会议" disabled={!model.connected || busy} onClick={beginRename}><Icon glyph="" /></button>}</h1>}
          {(view === 'chat' || view === 'meeting') && <p className="meta" title={view === 'meeting' ? meta : undefined}>{recording && view === 'meeting' && <RecordingPill startedAt={meeting?.metadata.started_at} />}<span className="meta-text">{view === 'chat' ? meeting ? meeting.metadata.title + ' · 根据会议记录回答' : '打开会议记录或开始录制后即可提问' : meta}</span></p>}
        </div>
        {view === 'meeting' && <button className={reviewing ? 'ui-button accent' : 'ui-button'} title="根据会议记录回答问题"  onClick={() => showView('chat')}><Icon glyph="" />会议问答</button>}
        {view === 'meeting' && !reviewing && <SummarySchedule configuration={model.configuration} connected={model.connected} busy={busy} />}
        <button className={live ? 'ui-button stop' : reviewing ? 'ui-button record-next' : 'ui-button accent'} disabled={!model.connected || (!model.active && (busy || (downloading && download.target === 'recognition'))) || model.active && (model.mode === 'captions' || model.mode === 'file' && model.state === 'draining')} onClick={() => void run(() => model.active ? call('session.stop', { session_id: model.session_id }) : start())}>{model.active ? <span className="stop-square" aria-hidden="true" /> : <Icon glyph="" />}{startLabel}</button>
        {reviewing && <>
          <Flyout className="next-options" label="下次录制或导入设置 · 音源、语言和参会人" trigger={<Icon glyph="" />}>
            {close => <div className="next-options-body"><strong>下次录制或导入</strong>{recordingOptions(close)}
              <small>{model.configuration.recording_retention === 'none' ? '现场录制不保存原始录音' : '现场录制保留原始录音'}</small>
            </div>}
          </Flyout>
          <MeetingToolbarActions {...commonActions} />
        </>}
      </div>
      {view === 'meeting' && !reviewing && <div className="toolbar" data-live={recording}>{recordingOptions()}
        <span className="source-hint">{model.audio_source.switching ? '正在切换音源…' : model.active && model.mode === 'meeting' && model.state === 'recording' ? '录制时可切换音源' : ''}</span><MeetingToolbarActions {...commonActions} /></div>}
      {updates.announce && view !== 'settings' && !model.active &&
        <UpdateNotice version={updates.announce} onDismiss={updates.dismiss} />}
      {view === 'meeting' && partialFile && <InfoBar severity="warning" action={hasCheckpoint && startup.supports_file_resume !== false &&
          <button className="ui-button accent" disabled={!model.connected || busy} onClick={() => void resumeFile()}>继续转写</button>}>
          {!hasCheckpoint ? '无法定位上次转写进度，已保留原记录。' : startup.supports_file_resume === false ? '当前版本不支持从上次进度恢复，请切换到新版识别服务。' : '请选择未改动的原文件，从已保存位置继续。'}重新导入会从头转写，另存为新会议。
        </InfoBar>}
      {(error || model.needsRefresh) && <InfoBar onDismiss={clearError} action={(!model.connected || model.needsRefresh)
        ? <button className="ui-button" disabled={busy} onClick={() => void run(() => state.connect())}>重新连接</button>
        : error.includes('模型') ? <button className="ui-button" disabled={locked} onClick={openModels}>管理模型</button> : undefined}>
        {error || '本地服务响应超时，请重新连接。'}</InfoBar>}
      {download && downloading && <div className="download-strip">
        <DownloadProgress download={download} />
        {download.target && download.generation !== undefined && <button className="ui-button" disabled={busy}
          onClick={() => void run(() => call('models.cancel', { target: download.target!, generation: download.generation! }))}>取消下载</button>}
      </div>}
      {view === 'meeting' && !model.active && !downloading && (missing || download?.state === 'failed') &&
        <InfoBar severity="warning" action={download?.state === 'failed'
          ? <button className="ui-button" disabled={locked}
              onClick={() => download.target === 'speakers' ? setVoicePanel('library') : openModels()}>查看并重试</button>
          : <>
            <button className="ui-button" disabled={locked} onClick={() => void run(async () => {
              await call('models.download', {}); await refreshModels();
            })}>下载所需模型</button>
            <button className="ui-button" disabled={locked} onClick={openModels}>选择本地模型</button>
          </>}>
          {download?.state === 'failed' ? download.message : '录制前需要准备识别模型和分段模型。'}
        </InfoBar>}
      {model.captureWarnings?.some(message => message !== error) && <InfoBar severity="warning" onDismiss={() => state.patch({ captureWarnings: [] })}>{model.captureWarnings.filter(message => message !== error).join(' ')}</InfoBar>}
      {view === 'meeting' && <ExportWarning meetingId={meeting?.metadata.id} error={meeting?.export_error ?? ''} connected={model.connected} busy={busy} />}
      {view === 'settings' && <SettingsView updates={updates} identify={participants !== undefined}
          onIdentify={identify => { saveRecordingPreferences({ identify }); setParticipants(identify ? [] : undefined); }}
          needsRefresh={model.needsRefresh} openModelsRequest={modelsRequest} onVoices={model.speakersAvailable ? ()=>setVoicePanel('library') : undefined} meetingId={meeting?.metadata.id} configuration={model.configuration} connected={model.connected} active={model.active} version={startup.version}
        busy={busy} devices={model.devices} selectedDevices={model.selectedDevices}
        onSelectDevice={(kind, id) => state.selectDevice(kind, id)}
        onReconnect={() => void run(() => state.connect())}
        onRefreshDevices={state.refreshDevices} onManageProfiles={() => showView('profiles')} />}
      {view === 'profiles' && <ProfilesView configuration={model.configuration} connected={model.connected} onBack={navigation.back} />}
      {view === 'meeting' ? <><div className="compact-tabs" role="tablist" aria-label="会议内容">
        <button type="button" className="ui-button" role="tab" aria-selected={tab === 'transcript'} onClick={() => setTab('transcript')}>
          <span>会议转写</span>{entries.length > 0 && <span className="compact-tab-count">{entries.length} 段</span>}
        </button>
        <button type="button" className="ui-button" role="tab" aria-selected={tab === 'summary'} onClick={() => setTab('summary')}>
          <span>AI 总结</span>{summaries.length > 0 && <span className="compact-tab-count">{summaries.length} 次</span>}
        </button>
      </div>
      <div className={'workspace tab-' + tab}>
        <section className="card transcript-card">
          <header>
            <strong className="card-title">会议转写</strong>
            <small className="card-meta">
              {entries.length > 0 && <span className="card-count">{entries.length} 段</span>}
              {live && <span className="card-live-status"> {meeting?.speakers ? '正在区分发言人' : '未开启发言人识别'}</span>}
              {entries.length > 0 && live && <span className="card-live-status"><span className="card-meta-sep" aria-hidden="true"> · </span>{following ? '自动滚动' : '已暂停自动滚动'}</span>}
            </small>
            <div className="card-tools">
              {((canReview && model.speakersAvailable) || meeting?.speakers) &&
                <Flyout label="发言人" className="speaker-actions" disabled={!model.connected || busy}
                  trigger={<>{progress?.busy ? '识别中' : '发言人'}<Icon glyph="" /></>}>
                  {close => <div className="speaker-actions-body">
                    {canReview && model.speakersAvailable && <button type="button" className="ui-button speaker-review"
                      onClick={() => { close(); setVoicePanel('meeting'); }}>{progress?.busy ? '查看识别进度' : '识别发言人'}</button>}
                    {meeting?.speakers && <button type="button" className="ui-button speaker-manage"
                      onClick={() => { close(); setSpeakerEntry(0); }}>名单与分组</button>}
                  </div>}
                </Flyout>}
              <IconButton className="card-tool card-tool-icon" label="搜索和筛选转写（Ctrl+F）" glyph=""
                aria-expanded={transcriptSearchOpen} aria-controls="transcript-search-bar"
                data-active={transcriptSearchOpen || isFilteringTranscript ? 'true' : undefined}
                onClick={() => {
                  if (transcriptSearchOpen) closeTranscriptSearch();
                  else {
                    setTranscriptSearchOpen(true);
                    requestAnimationFrame(() => transcriptSearchInput.current?.focus());
                  }
                }} />
              <TranscriptActions {...commonActions} />
            </div>
          </header>
          {transcriptSearchOpen && <div id="transcript-search-bar" className="transcript-search" role="search" aria-label="搜索和筛选转写"
            onKeyDown={event => {
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                closeTranscriptSearch();
              }
            }}>
            <div className="transcript-search-field">
              <Icon glyph="" />
              <input ref={transcriptSearchInput} className="ui-input" type="search" aria-label="搜索转写关键词"
                placeholder="搜索转写内容…" value={transcriptQuery}
                onChange={event => { setTranscriptQuery(event.target.value); setActiveMatchIndex(0); }}
                onKeyDown={event => {
                  if (event.key === 'Enter' && matchCount > 0) {
                    event.preventDefault();
                    setActiveMatchIndex(prev => stepMatchIndex(prev, matchCount, event.shiftKey ? -1 : 1));
                  }
                }} />
            </div>
            {speakerFilters.length > 0 && <select className="ui-select transcript-speaker-filter" aria-label="按发言人筛选"
              value={effectiveSpeakerFilter} onChange={event => { setSpeakerFilter(event.target.value); setActiveMatchIndex(0); }}>
              <option value="">全部发言人</option>
              {speakerFilters.map(option => <option key={option.key} value={option.key}>{option.label}（{option.count}）</option>)}
            </select>}
            <div className="transcript-search-nav">
              {searchResult.activeQuery ? <>
                <span className="transcript-search-count" role="status">{matchCount ? (currentMatchIndex + 1) + ' / ' + matchCount : '0 / 0'}</span>
                <IconButton className="card-tool card-tool-icon" label="上一处匹配（Shift+Enter）" glyph=""
                  disabled={matchCount === 0} onClick={() => setActiveMatchIndex(prev => stepMatchIndex(prev, matchCount, -1))} />
                <IconButton className="card-tool card-tool-icon" label="下一处匹配（Enter）" glyph=""
                  disabled={matchCount === 0} onClick={() => setActiveMatchIndex(prev => stepMatchIndex(prev, matchCount, 1))} />
              </> : effectiveSpeakerFilter && <span className="transcript-search-count" role="status">{displayedEntries.length} 段</span>}
              {(transcriptQuery || effectiveSpeakerFilter) && <button type="button" className="ui-button card-tool"
                onClick={clearTranscriptSearch}>重置</button>}
              <IconButton className="card-tool card-tool-icon" label="收起搜索（Esc）" glyph="" onClick={closeTranscriptSearch} />
            </div>
          </div>}
          {progress?.status && <div className="voice-progress">
            {progress.busy && !model.active
              ? <TaskProgress name="发言人识别进度" label={progress.status} percent={progress.percent} />
              : <span role="status">{progress.status}</span>}
          </div>}
          <div className="transcript-stage">
            <div className="transcript-hit-area">
              <div ref={transcriptScroll} className="card-content transcript-content" data-live-floating={live && !following && !isFilteringTranscript ? 'true' : undefined}
                onWheel={cancelTranscriptFollow} onPointerDown={event => {
                  cancelTranscriptFollow();
                  if (event.isPrimary && event.button === 0) transcriptPointer.current = { id: event.pointerId, type: event.pointerType };
                }} onScroll={event => {
                  if (transcriptFollowFrame.current === null) updateTranscriptFollow(event.currentTarget);
                }}>
                <TranscriptHistory key={meeting?.metadata.id} entries={displayedEntries} seek={canPlay ? seek : undefined} speakers={meeting?.speakers} edit={editSpeaker}
                  meetingId={meeting?.metadata.id ?? ''} edits={meeting?.edits} inspect={setCorrection}
                  highlightQuery={searchResult.activeQuery || undefined}
                  entryMatchOffsets={searchResult.activeQuery ? searchResult.entryMatchOffsets : undefined}
                  activeMatchEntryId={activeMatch?.entryId}
                  activeMatchGlobalIndex={currentMatchIndex >= 0 ? currentMatchIndex : undefined} />
                {!entries.length && <Empty glyph="" title={!live ? '还没有转写内容' : model.state === 'preparing' ? '正在准备识别…' : liveText}>{live ? '转写内容将实时显示。' : '选择「开始录制」，或从导航栏导入录音。'}</Empty>}
                {entries.length > 0 && !displayedEntries.length && <Empty glyph="" title="未找到匹配的转写内容">
                  请尝试更换关键词或切换发言人筛选。
                  <button type="button" className="ui-button transcript-empty-clear" onClick={clearTranscriptSearch}>清除搜索与筛选</button>
                </Empty>}
              </div>
            </div>
            {live && !following && entries.length > 0 && !isFilteringTranscript && <button type="button" className="ui-button back-to-latest" onClick={scrollToLatest}>
              <Icon glyph="" />回到最新
            </button>}
          </div>
          {canPlay && <RecordingPlayer key={meeting.metadata.id} ref={player} positions={playbackPositions} meetingId={meeting.metadata.id}
            entries={entries} visibleEntries={displayedEntries} pane={transcriptScroll} />}
          {(live || entries.length > 0) && <footer data-reviewing={reviewing || undefined}><span>{live ? liveText : span ? '转写已结束 · 共 ' + span : '共 ' + entries.length + ' 段'}</span>
            {meeting && entries.length > 0 && <SelectionAction meeting={meeting} pane={transcriptScroll}
              disabled={!model.connected || busy} open={setCorrection} />}
          </footer>}
        </section>
        <section className="card summary-card">
          <header>
            <strong className="card-title">AI 总结</strong>
            <small className="card-meta">{summaries.length > 0 && <span className="card-count">{summaries.length} 次</span>}</small>
            <div className="card-tools">{reviewing && <SummarySchedule configuration={model.configuration} connected={model.connected} busy={busy} />}<SummaryActions {...commonActions} summaryBusy={model.summary_busy} onSummaryState={state.setSummaryState} /></div>
          </header>
          <div ref={summaryScroll} className="card-content summary-content" onScroll={event => {
            const node = event.currentTarget;
            followSummary.current = node.scrollHeight - node.clientHeight - node.scrollTop < 40;
          }}>
            {summaries.length > 0 && hasEdits(meeting) &&
              <p className="correction-reminder">转写已修改，之前的总结不会自动更新。</p>}
            {summaries.map(summary => <SummaryRow key={meeting?.metadata.id + ':' + summary.id} summary={summary} fail={state.fail}
              onSeekTime={canSeekTranscript ? handleSeekTime : undefined} />)}
            {!summaries.length && <Empty glyph="" title="暂无 AI 总结">{model.configuration.automatic_summary ? `每 ${model.configuration.interval_minutes ?? 5} 分钟自动总结新发言。也可选择「立即总结」。` : '自动总结已关闭。转写开始后可选择「立即总结」。'}</Empty>}
          </div>
          {(!reviewing || model.summary_busy || (model.summary_state && model.summary_state !== '仅总结新增发言，转写自动保存')) && <footer>{model.summary_busy && <span className="spinner" />}<span>{model.summary_state}</span></footer>}
        </section>
      </div></> : view === 'chat' && <ChatView meeting={meeting} configuration={model.configuration}
        connected={model.connected} messages={model.chat} activity={model.chat_activity} context={model.chat_context} preview={model.chat_preview}
        question={question} setQuestion={setQuestionForCurrentMeeting} sendingQuestion={sendingQuestion}
        setSendingQuestion={setSendingForCurrentMeeting} onSeekTime={canSeekTranscript ? handleSeekTime : undefined} />}
    </main>
    {correction && meeting && correction.meetingId === meeting.metadata.id &&
      <CorrectionDialog target={correction} meeting={meeting} connected={model.connected}
          player={canPlay ? player : undefined} close={() => setCorrection(undefined)} />}
    {setupSpeakers && !model.active && <SpeakerSetup saveAudio={model.configuration.recording_retention !== 'none'}
      previous={meeting?.speakers?.settings.participants} recordingSettings={() => setRecordingSettings(true)} manage={() => setVoicePanel('library')} participants={participants} refresh={!voicePanel} close={() => setSetupSpeakers(false)}
      apply={names => { setParticipants(names); setSetupSpeakers(false); }} />}
    {updates.showHighlights && !model.active && !exitPrompt && exitStatus === null &&
      <AboutDialog panel="changes" version={startup.version} onClose={updates.closeHighlights} />}
    {recordingSettings && <Modal title="录音设置" className="speaker-modal" onClose={() => setRecordingSettings(false)}
      footer={<button className="ui-button" data-modal-close onClick={() => setRecordingSettings(false)}>关闭</button>}>
      <div className="speaker-body"><RecordingRetention configuration={model.configuration} connected={model.connected} busy={busy} /></div>
    </Modal>}
    {voicePanel && <VoicePanel progress={progress} key={meeting?.metadata.id} meeting={meeting} live={model.active} initialTab={voicePanel} close={() => setVoicePanel(null)} />}
    {speakerEntry !== null && meeting?.speakers && <SpeakerBindings key={meeting.metadata.id} speakers={meeting.speakers} anchor={speakerEntry ? speakerAnchor.current : undefined}
      entries={entries} meetingId={meeting.metadata.id} entryId={speakerEntry || undefined}
      connected={model.connected} close={() => setSpeakerEntry(null)} />}
    {exitPrompt && <Modal title={exitPrompt.task} role="alertdialog" onClose={() => setExitPrompt(undefined)}
      description={exitPrompt.action === '结束录制并退出' ? '退出会结束本场录制并保存已录内容。' : '退出会中止当前任务。最小化到托盘可以继续运行。'}
      footer={<>
        <button data-modal-focus className="ui-button accent" onClick={() => setExitPrompt(undefined)}>{exitPrompt.action === '结束录制并退出' ? '继续录制' : '继续运行'}</button>
        <button className="ui-button" onClick={() => void run(async () => { await hide_to_tray(); setExitPrompt(undefined); })}>最小化到托盘</button>
        <button className="ui-button" onClick={() => void finishExit(exitPrompt)}>{exitPrompt.action}</button>
      </>} />}
    {exitStatus !== null && <Modal title={exitStatus ? '尚未退出' : '正在保存并退出…'} role="alertdialog" busy={!exitStatus}
      onClose={() => { if (exitStatus) setExitStatus(null); }}
      description={exitStatus || '正在保存笔记和转写…'}
      footer={exitStatus && <>
        {(!model.connected || model.needsRefresh) && <button className="ui-button" disabled={busy}
          onClick={() => void run(async () => { await state.connect(); setExitStatus(null); })}>重新连接</button>}
        <button className="ui-button" onClick={() => setExitStatus(null)}>返回</button>
      </>} />}
    {menu && <HistoryMenu menu={menu} connected={model.connected} busy={busy} active={model.active} locked={locked}
      onClose={closeMenu}
      openMeeting={() => state.open(menu.item)}
      onRename={() => {
        const target = menu.item;
        closeMenu(false);
        void run(async () => {
          if (!await state.open(target)) return;
          showView('meeting');
          setTitle(state.value.meeting?.metadata.title ?? '');
          setRenaming(true);
        });
      }}
      onDelete={() => {
        const target = menu.item;
        closeMenu(false);
        setDeleting(target);
      }} />}
    {deleting && <Modal title="删除会议？" role="alertdialog" className="delete-modal" busy={busy}
      description={<>将永久删除“{deleting.title}”的整个会议目录，包括本地录音、转写、AI 总结、问答记录、导出文件和目录内的其他文件。独立笔记和目录外的原始文件会保留。</>}
      onClose={() => { if (!busy) setDeleting(null); }}
      footer={<>
        <button className="ui-button danger" disabled={busy} onClick={() => void run(async () => {
          const target = deleting;
          await state.delete(target);
          if (target.id) navigation.clearQuestion(target.id);
          setDeleting(null);
        })}>删除</button>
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
