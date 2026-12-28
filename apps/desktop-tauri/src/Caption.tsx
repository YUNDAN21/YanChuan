import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type CSSProperties } from 'react';
import { afterPaint, dragWindow, resizeWindow, listen } from './bridge';
import {
  CAPTION_FONT_MAX,
  CAPTION_FONT_MIN,
  CAPTION_FONT_STEP,
  DEFAULT_CAPTION_PREFS,
  captionFontShortcut,
  captionSizes,
  captionSplitWidth,
  loadCaptionPrefs,
  saveCaptionPrefs,
  stepCaptionFontSize,
  type CaptionPrefs,
} from './captionPrefs';
import { initial, time } from './model';
import { backend_call as call, captions_ready, captions_resize, captions_set_watch, captions_state, reportCaption } from './protocol/client';
import type { AudioSource, CaptionState, Language, StartupInfo } from './protocol/types';
import { actionState, run, showActionError } from './state/actions';
import { requestCaptionClose } from './state/captionClose';
import { CaptionTranslationSettings } from './features/settings';
import { captionWindowExpanded, compact, matching, translationIndex, translationLabel } from './state/projections';
import './Caption.css';

interface SplitEntry {
  session: string | null;
  width: number;
  fontSize: number;
  text: string;
  lines: Promise<string[]> | string[];
}
interface Row { key: string; text: string; time: string; translation?: string; pending?: boolean }
export default function Caption({ startup }: { startup: StartupInfo }) {
  const [model, setModel] = useState<CaptionState>({ ...initial, configuration: { appearance: startup.theme, captions: initial.configuration.captions } });
  const [rows, setRows] = useState<Row[]>([]), [expanded, setExpanded] = useState(false);
  const [watching, setWatching] = useState(false), [hovered, setHovered] = useState(true);
  const [translationSettingsOpen, setTranslationSettingsOpen] = useState(false);
  const [renderError, setError] = useState(''), [width, setWidth] = useState(() => globalThis.innerWidth ?? 780);
  const { busy, notice, error } = useSyncExternalStore(actionState.subscribe, actionState.snapshot, actionState.snapshot);
  const [prefs, setPrefs] = useState<CaptionPrefs>(() => loadCaptionPrefs());
  const revision = useRef(0), leaveTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const cache = useRef(new Map<string, SplitEntry>()), history = useRef<HTMLDivElement>(null), following = useRef(true);
  const chrome = !watching && (hovered || expanded || translationSettingsOpen);
  const fail = (value: unknown) => setError(value instanceof Error ? value.message : String(value));
  const updatePrefs = (patch: Partial<CaptionPrefs>) => {
    setPrefs(current => saveCaptionPrefs({ ...current, ...patch }));
  };
  useEffect(() => {
    const stop = listen<string>('caption-close-error', showActionError);
    return () => { void stop.then(unlisten => unlisten(), fail); };
  }, []);
  useEffect(() => {
    if (watching || translationSettingsOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const action = captionFontShortcut(event);
      if (!action) return;
      event.preventDefault();
      setPrefs(current => saveCaptionPrefs({
        ...current,
        fontSize: action === 'reset'
          ? DEFAULT_CAPTION_PREFS.fontSize
          : stepCaptionFontSize(current.fontSize, action === 'increase' ? CAPTION_FONT_STEP : -CAPTION_FONT_STEP),
      }));
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [watching, translationSettingsOpen]);
  useEffect(() => {
    document.documentElement.classList.add('caption-page');
    let alive = true, latest: CaptionState | undefined, stop: (() => void) | undefined;
    const accept = (value: CaptionState | null) => {
      if (!alive || !value) return;
      if (latest && ((value.captionEpoch ?? 0) < (latest.captionEpoch ?? 0) ||
        (value.captionEpoch === latest.captionEpoch && (value.captionRevision ?? 0) < (latest.captionRevision ?? 0)))) return;
      const old = latest?.configuration.captions, next = value.configuration.captions;
      if (latest?.session_id !== value.session_id) following.current = true;
      if (latest?.captionEpoch !== value.captionEpoch || latest?.session_id !== value.session_id ||
        old?.enabled !== next.enabled || old.display_mode !== next.display_mode ||
        old.target_language !== next.target_language || old.api_profile_id !== next.api_profile_id) setRows([]);
      latest = value;
      revision.current++;
      setModel(value);
      if (typeof value.watching === 'boolean') setWatching(value.watching);
    };
    void (async () => {
      stop = await listen<CaptionState>('caption-state', accept);
      if (!alive) { stop(); return; }
      const before = latest;
      const value = await captions_state();
      if (before === latest) accept(value);
    })().catch(fail);
    const resized = () => setWidth(innerWidth);
    addEventListener('resize', resized);
    return () => { alive = false; stop?.(); removeEventListener('resize', resized); clearTimeout(leaveTimer.current); document.documentElement.classList.remove('caption-page'); };
  }, []);
  useLayoutEffect(() => {
    if (model.captionEpoch !== undefined) void captions_ready({ epoch: model.captionEpoch }).catch(fail);
  }, [model.captionEpoch]);
  useEffect(() => { document.documentElement.dataset.theme = model.configuration?.appearance ?? startup.theme; }, [model.configuration?.appearance, startup.theme]);
  useEffect(() => {
    const current = ++revision.current;
    const sizes = captionSizes(prefs.fontSize);
    const splitFontSize = expanded ? sizes.history : sizes.compact;
    async function render(): Promise<Row[]> {
      const settings = model.configuration.captions;
      if (settings.enabled && settings.display_mode !== 'original' &&
        (settings.display_mode === 'translated' || model.translation_units?.length || !model.captions?.length)) {
        cache.current.clear();
        if (!expanded) return compact(model)!.map((text, index) => ({ key: String(index), text, time: '' }));
        const index = translationIndex(model.translations ?? []);
        return (model.translation_units ?? []).map(unit => {
          const result = matching(unit, settings, index);
          const translation = translationLabel(result, !index.size && !!model.translation_state);
          return { key: unit.key, time: time(unit.start_seconds), text: settings.display_mode === 'translated' ? translation : unit.text, translation: settings.display_mode === 'translated' ? '' : translation, pending: unit.pending };
        });
      }
      const entries = [...(expanded ? model.captions ?? [] : (model.captions ?? []).slice(-2)), ...(model.pending ? [model.pending] : [])];
      const context = document.createElement('canvas').getContext('2d')!;
      context.font = `${expanded ? 400 : 600} ${splitFontSize}px "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", sans-serif`;
      const available = captionSplitWidth(width, expanded, prefs.backdrop);
      // Retain one layout per live entry, including at most one pending revision.
      // A newer render can share an in-flight split, but never publish stale rows.
      const live = new Set(entries.map(entry => entry.key));
      for (const key of cache.current.keys()) if (!live.has(key)) cache.current.delete(key);
      const output: Row[] = [];
      for (const entry of entries) {
        let split = cache.current.get(entry.key);
        if (!split || split.session !== model.session_id || split.width !== available || split.fontSize !== splitFontSize || split.text !== entry.text) {
          const glyph_widths: Record<string, number> = {};
          for (const glyph of Array.from(entry.text)) glyph_widths[glyph] = context.measureText(glyph).width;
          const lines = call('subtitle.split', { text: entry.text, width: available, glyph_widths });
          split = { session: model.session_id, width: available, fontSize: splitFontSize, text: entry.text, lines };
          cache.current.set(entry.key, split);
        }
        if (!Array.isArray(split.lines)) {
          try { split.lines = await split.lines; }
          catch (error) {
            if (cache.current.get(entry.key) === split) cache.current.delete(entry.key);
            throw error;
          }
          if (current !== revision.current) return [];
        }
        split.lines.forEach((text, index) => output.push({ key: entry.key + ':' + index, text, time: index === 0 ? time(entry.start_seconds) : '', pending: entry.pending }));
      }
      return expanded ? output : output.slice(-2);
    }
    void render().then(async value => {
      if (current !== revision.current) return;
      setRows(value); setError('');
      if (!startup.verify_pcm && !startup.scene) return;
      await afterPaint();
      if (current !== revision.current) return;
      await reportCaption({ ready: true, session_id: model.session_id, active: model.active, connected: model.connected, caption_count: model.captionCount ?? model.captions?.length ?? 0, rows: value.map(row => row.text), expanded, width: innerWidth, height: innerHeight });
    }).catch(value => { if (current === revision.current) fail(value); });
  }, [model, width, expanded, prefs.fontSize, prefs.backdrop, startup.verify_pcm, startup.scene]);
  useEffect(() => { void captions_resize({ expanded: captionWindowExpanded(expanded, translationSettingsOpen), history: expanded, epoch: model.captionEpoch }).catch(fail); }, [expanded, translationSettingsOpen, model.captionEpoch]);
  useEffect(() => { if (following.current && history.current) history.current.scrollTop = history.current.scrollHeight; }, [rows]);
  const startLabel = model.active && model.mode === 'captions' ? '停止字幕' : '开始字幕';
  const sizes = captionSizes(prefs.fontSize);
  const surfaceStyle = {
    '--caption-font-size': `${sizes.compact}px`,
    '--caption-history-size': `${sizes.history}px`,
    '--caption-translation-size': `${sizes.translation}px`,
  } as CSSProperties;
  return <div className={'caption-surface ' + (!chrome ? 'watching ' : '') + (expanded ? 'expanded' : '')}
    data-backdrop={prefs.backdrop} style={surfaceStyle}
    onPointerEnter={() => { clearTimeout(leaveTimer.current); setHovered(true); }}
    onPointerLeave={() => { leaveTimer.current = setTimeout(() => setHovered(false), 180); }}>
    <header className="caption-chrome" onPointerDown={event => { if (!(event.target as Element).closest('button')) void dragWindow().catch(fail); }}><strong>言川</strong><button type="button" className="ui-button" title="关闭字幕" aria-label="关闭字幕" onClick={requestCaptionClose}><i className="ui-glyph" aria-hidden="true">&#xE711;</i></button></header>
    <div className="caption-controls caption-chrome">
      <select className="ui-select" aria-label="音源" value={prefs.source} disabled={model.active} onChange={event => updatePrefs({ source: event.target.value as AudioSource })}><option value="system">系统声音</option><option value="microphone">麦克风</option><option value="both">系统 + 麦克风</option></select>
      <select className="ui-select" aria-label="语言" value={prefs.language} disabled={model.active} onChange={event => updatePrefs({ language: event.target.value as Language })}><option value="auto">自动检测</option><option value="zh">中文</option><option value="ja">日本語</option><option value="en">English</option></select>
      <button type="button" className="ui-button accent" title={startLabel} aria-label={startLabel} disabled={!model.connected || (!model.active && busy) || model.active && model.mode !== 'captions'} onClick={() => void run(() => model.active ? call('session.stop', { session_id: model.session_id }) : call('session.start', { mode: 'captions', title: '', file: null, selection: { ...model.selection, source: prefs.source, language: prefs.language } }))}><i className="ui-glyph" aria-hidden="true">{model.active ? '' : ''}</i></button>
    </div>
    {expanded ? <div ref={history} className="caption-history" onScroll={event => { const node = event.currentTarget; following.current = node.scrollHeight - node.scrollTop - node.clientHeight < 36; }}>{rows.map(row => <article key={row.key}><time>{row.time}</time><div><p>{row.text}</p>{row.translation && <p className="translation">{row.translation}</p>}</div></article>)}</div> : <section className="outlined" aria-live="polite"><div className="caption-lines">{(rows.length ? rows : [{ key: 'empty', text: '字幕将在这里显示' }]).map(row => <div key={row.key}>{row.text}</div>)}</div></section>}
    {notice && <div className="notice caption-notice" role="status">{notice}</div>}
    <button type="button" className="ui-button caption-resize" title="调整字幕窗口大小" aria-label="调整字幕窗口大小" onPointerDown={event => { if (event.button === 0) void resizeWindow('SouthEast').catch(fail); }}><i className="ui-glyph" aria-hidden="true"></i></button>
    <footer className="caption-chrome">
      <span title={error || renderError || model.error || model.translation_state || model.status}>{error || renderError || model.error || model.translation_state || model.status}</span>
      <div className="caption-style-controls" role="group" aria-label="字幕样式">
        <button type="button" className="ui-button caption-style-btn" title="减小字号（Ctrl+-）" aria-label="减小字号"
          disabled={prefs.fontSize <= CAPTION_FONT_MIN}
          onClick={() => updatePrefs({ fontSize: stepCaptionFontSize(prefs.fontSize, -CAPTION_FONT_STEP) })}>A-</button>
        <span className="caption-size-value" title="双击或按 Ctrl+0 重置默认字号"
          onDoubleClick={() => updatePrefs({ fontSize: DEFAULT_CAPTION_PREFS.fontSize })}>{prefs.fontSize}</span>
        <button type="button" className="ui-button caption-style-btn" title="增大字号（Ctrl++）" aria-label="增大字号"
          disabled={prefs.fontSize >= CAPTION_FONT_MAX}
          onClick={() => updatePrefs({ fontSize: stepCaptionFontSize(prefs.fontSize, CAPTION_FONT_STEP) })}>A+</button>
        <button type="button" className="ui-button caption-style-btn caption-backdrop-btn" aria-pressed={prefs.backdrop === 'dark'}
          title={prefs.backdrop === 'dark' ? '关闭半透明黑底' : '开启半透明黑底（透明置顶穿透模式同样生效）'}
          aria-label="半透明黑底"
          onClick={() => updatePrefs({ backdrop: prefs.backdrop === 'dark' ? 'none' : 'dark' })}>黑底</button>
      </div>
      <CaptionTranslationSettings settings={model.configuration.captions} profiles={model.translationProfiles ?? []} connected={model.connected} busy={busy} onOpenChange={setTranslationSettingsOpen} />
      <button type="button" className="ui-button" title="透明置顶后，鼠标将穿透字幕窗口。再次点击主窗口的「实时字幕」可恢复操作。" aria-label="透明置顶" onClick={() => void run(async () => { await captions_set_watch({ enabled: true }); setWatching(true); await afterPaint(); })}><i className="ui-glyph" aria-hidden="true"></i></button>
      <button type="button" className="ui-button" title={expanded ? '收起历史' : '展开历史'} aria-label={expanded ? '收起历史' : '展开历史'} onClick={() => { following.current = true; setExpanded(!expanded); }}><i className="ui-glyph" aria-hidden="true">{expanded ? '' : ''}</i></button>
    </footer>
  </div>;
}
