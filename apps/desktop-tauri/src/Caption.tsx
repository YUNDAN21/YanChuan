import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { afterPaint, dragWindow, resizeWindow, listen } from './bridge';
import { initial, time } from './model';
import { backend_call as call, captions_presentation, captions_resize, captions_set_watch, captions_state } from './protocol/client';
import type { AudioSource, CaptionState, Language, StartupInfo } from './protocol/types';
import { actionState, run } from './state/actions';
import { requestCaptionClose } from './state/captionClose';
import { CaptionTranslationSettings } from './features/settings';
import { captionWindowExpanded, compact, matching } from './state/projections';

interface Row { key: string; text: string; time: string; translation?: string; pending?: boolean }
export default function Caption({ startup }: { startup: StartupInfo }) {
  const [model, setModel] = useState<CaptionState>({ ...initial, configuration: { appearance: startup.theme, captions: initial.configuration.captions } });
  const [rows, setRows] = useState<Row[]>([]), [expanded, setExpanded] = useState(false);
  const [watching, setWatching] = useState(false), [hovered, setHovered] = useState(true);
  const [translationSettingsOpen, setTranslationSettingsOpen] = useState(false);
  const [renderError, setError] = useState(''), [width, setWidth] = useState(() => globalThis.innerWidth ?? 780);
  const { busy, notice, error } = useSyncExternalStore(actionState.subscribe, actionState.snapshot, actionState.snapshot);
  const [source, setSource] = useState<AudioSource>('system'), [language, setLanguage] = useState<Language>('auto');
  const revision = useRef(0), leaveTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const cache = useRef(new Map<string, string[]>()), history = useRef<HTMLDivElement>(null), following = useRef(true);
  const chrome = !watching && (hovered || expanded || translationSettingsOpen);
  const fail = (value: unknown) => setError(value instanceof Error ? value.message : String(value));
  useEffect(() => {
    document.documentElement.classList.add('caption-page');
    let alive = true, stateRevision = 0, stop: (() => void) | undefined;
    const accept = (value: Partial<CaptionState>) => {
      if (!alive) return;
      setModel(current => ({ ...current, ...value }));
      if (typeof value.watching === 'boolean') setWatching(value.watching);
    };
    void (async () => {
      stop = await listen<Partial<CaptionState>>('caption-state', value => { stateRevision++; accept(value); });
      if (!alive) { stop(); return; }
      const before = stateRevision;
      const value = await captions_state();
      if (before === stateRevision) accept(value);
    })().catch(fail);
    const resized = () => setWidth(innerWidth);
    addEventListener('resize', resized);
    return () => { alive = false; stop?.(); removeEventListener('resize', resized); clearTimeout(leaveTimer.current); document.documentElement.classList.remove('caption-page'); };
  }, []);
  useEffect(() => { document.documentElement.dataset.theme = model.configuration?.appearance ?? startup.theme; }, [model.configuration?.appearance, startup.theme]);
  useEffect(() => {
    const current = ++revision.current;
    async function render(): Promise<Row[]> {
      const translated = model.configuration?.captions?.display_mode === 'translated' || model.translation_units?.length || !model.captions?.length ? compact(model) : null;
      if (translated) {
        if (!expanded) return translated.map((text, index) => ({ key: String(index), text, time: '' }));
        const settings = model.configuration.captions;
        return (model.translation_units ?? []).map(unit => {
          const result = matching(unit, settings, model.translations ?? []);
          const translation = result?.state === 'ready' ? result.text : result?.state === 'error' ? '翻译失败' : result?.state === 'skipped' ? '未翻译' : '翻译中…';
          return { key: unit.key, time: time(unit.start_seconds), text: settings.display_mode === 'translated' ? translation : unit.text, translation: settings.display_mode === 'translated' ? '' : translation, pending: unit.pending };
        });
      }
      const entries = [...(expanded ? model.captions ?? [] : (model.captions ?? []).slice(-2)), ...(model.pending ? [model.pending] : [])];
      const context = document.createElement('canvas').getContext('2d')!;
      context.font = '600 26px "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", sans-serif';
      const available = Math.max(40, width - 40 - (expanded ? 108 : 0));
      const output: Row[] = [];
      for (const entry of entries) {
        const key = available + ':' + entry.key + ':' + entry.text;
        let lines = cache.current.get(key);
        if (!lines) {
          const glyph_widths: Record<string, number> = {};
          for (const glyph of Array.from(entry.text)) glyph_widths[glyph] = context.measureText(glyph).width;
          lines = await call('subtitle.split', { text: entry.text, width: available, glyph_widths });
          if (current !== revision.current) return [];
          if (!entry.pending) { if (cache.current.size >= 256) cache.current.delete(cache.current.keys().next().value!); cache.current.set(key, lines); }
        }
        lines.forEach((text, index) => output.push({ key: entry.key + ':' + index, text, time: index === 0 ? time(entry.start_seconds) : '', pending: entry.pending }));
      }
      return expanded ? output : output.slice(-2);
    }
    void render().then(async value => {
      if (current !== revision.current) return;
      setRows(value); setError('');
      await afterPaint();
      if (current !== revision.current) return;
      await captions_presentation({ value: { ready: true, session_id: model.session_id, active: model.active, connected: model.connected, caption_count: model.captions?.length ?? 0, rows: value.map(row => row.text), expanded, width: innerWidth, height: innerHeight } });
    }).catch(value => { if (current === revision.current) fail(value); });
  }, [model, width, expanded]);
  useEffect(() => { void captions_resize({ expanded: captionWindowExpanded(expanded, translationSettingsOpen) }).catch(fail); }, [expanded, translationSettingsOpen]);
  useEffect(() => { if (following.current && history.current) history.current.scrollTop = history.current.scrollHeight; }, [rows]);
  const startLabel = model.active && model.mode === 'captions' ? '停止字幕' : '开始字幕';
  return <div className={'caption-surface ' + (!chrome ? 'watching ' : '') + (expanded ? 'expanded' : '')} onPointerEnter={() => { clearTimeout(leaveTimer.current); setHovered(true); }} onPointerLeave={() => { leaveTimer.current = setTimeout(() => setHovered(false), 180); }}>
    <header className="caption-chrome" onPointerDown={event => { if (!(event.target as Element).closest('button')) void dragWindow().catch(fail); }}><strong>言川</strong><button className="ui-button" title="关闭字幕" aria-label="关闭字幕" onClick={() => void run(async () => { if (model.active && model.mode === 'captions') await call('session.stop'); requestCaptionClose(); })}><i className="ui-glyph" aria-hidden="true"></i></button></header>
    <div className="caption-controls caption-chrome"><select className="ui-select" aria-label="音源" value={source} disabled={model.active} onChange={event => setSource(event.target.value as AudioSource)}><option value="system">系统声音</option><option value="microphone">麦克风</option><option value="both">系统 + 麦克风</option></select><select className="ui-select" aria-label="语言" value={language} disabled={model.active} onChange={event => setLanguage(event.target.value as Language)}><option value="auto">自动语言</option><option value="zh">中文</option><option value="ja">日本語</option><option value="en">English</option></select><button className="ui-button accent" title={startLabel} aria-label={startLabel} disabled={!model.connected || busy || model.active && model.mode !== 'captions'} onClick={() => void run(() => model.active ? call('session.stop') : call('session.start', { mode: 'captions', title: '', file: null, selection: { ...model.selection, source, language } }))}><i className="ui-glyph" aria-hidden="true">{model.active ? '' : ''}</i></button></div>
    {expanded ? <div ref={history} className="caption-history" onScroll={event => { const node = event.currentTarget; following.current = node.scrollHeight - node.scrollTop - node.clientHeight < 36; }}>{rows.map(row => <article key={row.key}><time>{row.time}</time><div><p>{row.text}</p>{row.translation && <p className="translation">{row.translation}</p>}</div></article>)}</div> : <section className="outlined" aria-live="polite">{(rows.length ? rows : [{ key: 'empty', text: '字幕将在这里显示' }]).map(row => <div key={row.key}>{row.text}</div>)}</section>}
    {notice && <div className="notice caption-notice" role="status">{notice}</div>}
    <button className="ui-button caption-resize" title="调整字幕窗口大小" aria-label="调整字幕窗口大小" onPointerDown={event => { if (event.button === 0) void resizeWindow('SouthEast').catch(fail); }}><i className="ui-glyph" aria-hidden="true"></i></button>
    <footer className="caption-chrome"><span title={error || renderError || model.error || model.translation_state || model.status}>{error || renderError || model.error || model.translation_state || model.status}</span><CaptionTranslationSettings settings={model.configuration.captions} profiles={model.translationProfiles ?? []} connected={model.connected} busy={busy} onOpenChange={setTranslationSettingsOpen} /><button className="ui-button" title="透明观看，从主窗口再次打开字幕可恢复操作" aria-label="透明观看" onClick={() => void run(async () => { await captions_set_watch({ enabled: true }); setWatching(true); await afterPaint(); })}><i className="ui-glyph" aria-hidden="true"></i></button><button className="ui-button" title={expanded ? '收起历史' : '展开历史'} aria-label={expanded ? '收起历史' : '展开历史'} onClick={() => { following.current = true; setExpanded(!expanded); }}><i className="ui-glyph" aria-hidden="true">{expanded ? '' : ''}</i></button></footer>
  </div>;
}
