import { forwardRef, useEffect, useImperativeHandle, useRef, useState, type RefObject } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import { isTauri } from '../../bridge';
import { time } from '../../model';
import type { TranscriptEntry } from '../../protocol/types';
import { IconButton } from '../../ui/IconButton';
import {
  clampSeekTime, entryAt, formatPlaybackRate, loadPlaybackPreferences, normalizePlaybackRate,
  PLAYBACK_RATES, PLAYBACK_STEP_SECONDS, savePlaybackPreferences, stepSeekTime,
} from './playbackLogic';

export interface PlayerControl { seek(seconds: number): void; pause(): void }

interface Props {
  meetingId: string;
  positions?: Map<string, number>;
  entries: TranscriptEntry[];
  visibleEntries?: TranscriptEntry[];
  pane: RefObject<HTMLDivElement | null>;
}

const SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' ']);

function scrollRowIntoPane(container: HTMLElement, row: HTMLElement) {
  const paneRect = container.getBoundingClientRect();
  const rowRect = row.getBoundingClientRect();
  if (paneRect.height <= 0 || rowRect.height <= 0) return;
  const margin = Math.min(28, paneRect.height * 0.15);
  if (rowRect.top >= paneRect.top + margin && rowRect.bottom <= paneRect.bottom - margin) return;
  const offset = rowRect.top - paneRect.top + container.scrollTop;
  const targetTop = Math.max(0, offset - (container.clientHeight - rowRect.height) * 0.35);
  if (typeof container.scrollTo === 'function') container.scrollTo({ top: targetTop, behavior: 'smooth' });
  else container.scrollTop = targetTop;
}

export const RecordingPlayer = forwardRef<PlayerControl, Props>(function RecordingPlayer({ meetingId, positions, entries, visibleEntries, pane }, control) {
  const media = useRef<HTMLAudioElement>(null);
  const pending = useRef<number | null>(positions?.get(meetingId) ?? null);
  const skipScrollEntry = useRef<number | undefined>(undefined);
  const scrollFromControl = useRef(false);
  const [preferences, setPreferences] = useState(() => loadPlaybackPreferences());
  const rateRef = useRef(preferences.rate);
  rateRef.current = preferences.rate;
  const [duration, setDuration] = useState(0);
  const [at, setAt] = useState(pending.current ?? 0);
  const [playing, setPlaying] = useState(false);
  const [detached, setDetached] = useState(false);
  const [error, setError] = useState('');
  const [track, setTrack] = useState('mix');
  const split = entries.some(e => /^live:(mic|system):/.test(e.source_key));
  const resume = useRef(false);
  const current = entryAt(entries, at, track);
  function switchTrack(next: string) {
    const audio = media.current;
    if (!audio || track === next) return;
    pending.current = pending.current ?? audio.currentTime;
    resume.current = resume.current || !audio.paused;
    audio.pause();
    setTrack(next);
    if (isTauri) audio.src = convertFileSrc(meetingId, 'recording') + '?track=' + next;
  }
  const { rate, follow } = preferences;

  useEffect(() => {
    if (current === undefined) return;
    const row = pane.current?.querySelector(`[data-entry-text="${current}"]`)?.closest('article');
    row?.setAttribute('data-playing', 'true');
    return () => row?.removeAttribute('data-playing');
  }, [current, pane, visibleEntries]);

  useEffect(() => {
    if (current === undefined) return;
    const container = pane.current;
    const row = container?.querySelector(`[data-entry-text="${current}"]`)?.closest('article');
    if (container && row && follow && !detached) {
      if (skipScrollEntry.current === current) {
        skipScrollEntry.current = undefined;
      } else if (playing || scrollFromControl.current) {
        skipScrollEntry.current = undefined;
        scrollFromControl.current = false;
        scrollRowIntoPane(container, row);
      }
    } else {
      skipScrollEntry.current = undefined;
      scrollFromControl.current = false;
    }
  }, [current, pane, follow, detached, playing]);

  useEffect(() => {
    const container = pane.current;
    if (!container || !follow || !playing) return;
    const detach = () => setDetached(true);
    const onKeyDown = (event: KeyboardEvent) => {
      if (SCROLL_KEYS.has(event.key)) setDetached(true);
    };
    container.addEventListener('wheel', detach, { passive: true });
    container.addEventListener('touchstart', detach, { passive: true });
    container.addEventListener('pointerdown', detach, { passive: true });
    container.addEventListener('keydown', onKeyDown);
    return () => {
      container.removeEventListener('wheel', detach);
      container.removeEventListener('touchstart', detach);
      container.removeEventListener('pointerdown', detach);
      container.removeEventListener('keydown', onKeyDown);
    };
  }, [pane, follow, playing]);

  useEffect(() => {
    const audio = media.current;
    if (audio) audio.playbackRate = rate;
  }, [rate]);

  useEffect(() => {
    const audio = media.current;
    if (!audio) return;
    if (isTauri) audio.src = convertFileSrc(meetingId, 'recording');
    audio.playbackRate = rateRef.current;
    return () => {
      const seconds = pending.current ?? audio.currentTime;
      if (positions && Number.isFinite(seconds)) positions.set(meetingId, audio.ended ? 0 : seconds);
      if (!isTauri) return;
      audio.pause();
      audio.removeAttribute('src');
      audio.load();
    };
  }, [meetingId, positions]);

  function updatePreferences(patch: Partial<typeof preferences>) {
    setPreferences(prev => {
      const next = { ...prev, ...patch };
      savePlaybackPreferences(next);
      return next;
    });
  }

  function seek(seconds: number, options?: { fromControl?: boolean; preserveViewport?: boolean }) {
    const audio = media.current;
    if (!audio || !Number.isFinite(seconds)) return;
    const value = clampSeekTime(seconds, audio.duration);
    if (options?.preserveViewport) skipScrollEntry.current = entryAt(entries, value);
    if (options?.fromControl) {
      skipScrollEntry.current = undefined;
      scrollFromControl.current = true;
      setDetached(false);
    } else {
      setDetached(false);
    }
    if (!Number.isFinite(audio.duration)) {
      pending.current = value;
      setAt(value);
      return;
    }
    pending.current = null;
    // Changing currentTime preserves the user's play/pause choice.
    audio.currentTime = value;
    setAt(audio.currentTime);
  }

  function seekBy(delta: number) {
    const audio = media.current;
    const base = audio && Number.isFinite(audio.duration) ? audio.currentTime : at;
    seek(stepSeekTime(base, delta, audio?.duration ?? duration), { fromControl: true });
  }

  useImperativeHandle(control, () => ({
    seek: seconds => seek(seconds, { preserveViewport: true }),
    pause: () => { resume.current = false; media.current?.pause(); },
  }));

  function metadata() {
    const audio = media.current;
    if (!audio || !Number.isFinite(audio.duration)) return;
    audio.playbackRate = rate;
    setDuration(audio.duration);
    if (pending.current !== null) seek(pending.current, { preserveViewport: true });
    if (resume.current) {
      resume.current = false;
      if (audio.paused) void toggle();
    }
  }

  async function toggle() {
    const audio = media.current;
    if (!audio) return;
    if (!audio.paused) { audio.pause(); return; }
    try {
      setError('');
      audio.playbackRate = rate;
      if (audio.ended) seek(0, { fromControl: true });
      await audio.play();
    } catch (e) {
      if (media.current === audio && (e as Error).name !== 'AbortError') setError('无法播放录音，请检查原文件。');
    }
  }

  function toggleFollow() {
    if (follow && detached) {
      setDetached(false);
      if (current !== undefined && pane.current) {
        const row = pane.current.querySelector(`[data-entry-text="${current}"]`)?.closest('article');
        if (row) scrollRowIntoPane(pane.current, row);
      }
      return;
    }
    const next = !follow;
    setDetached(false);
    updatePreferences({ follow: next });
    if (next && current !== undefined && pane.current) {
      const row = pane.current.querySelector(`[data-entry-text="${current}"]`)?.closest('article');
      if (row) scrollRowIntoPane(pane.current, row);
    }
  }

  const followActive = follow && !detached;
  const followLabel = follow && detached ? '回到当前句' : '跟随';
  const followTitle = follow && detached
    ? '已手动回看并暂停跟随，点击回到当前播放句'
    : follow ? '播放时跟随当前句滚动（点击关闭）' : '开启播放时跟随当前句滚动';

  return <div className="recording-player" role="group" aria-label="会议录音">
    <audio ref={media} preload="metadata" onLoadedMetadata={metadata} onDurationChange={metadata}
      onTimeUpdate={e => { if (pending.current === null) setAt(e.currentTarget.currentTime); }}
      onPlay={() => { if (media.current) media.current.playbackRate = rate; setPlaying(true); }}
      onPause={() => setPlaying(false)} onEnded={() => setPlaying(false)}
      onError={e => { if (e.currentTarget.hasAttribute('src')) setError('录音不可用，请检查原文件或音频格式。'); }} />
    {error ? <><span role="status">{error}</span><button type="button" className="ui-button" onClick={() => {
      setError(''); setDuration(0); setAt(0); setPlaying(false); setDetached(false); media.current?.load();
    }}>重试</button></> : <>
      <div className="player-transport">
        <button type="button" className="ui-button player-step" aria-label="后退 5 秒" title="后退 5 秒"
          disabled={!duration} onClick={() => seekBy(-PLAYBACK_STEP_SECONDS)}>-5s</button>
        <IconButton label={playing ? '暂停录音播放' : '播放录音'} glyph={playing ? '\uE769' : '\uE768'}
          disabled={!duration} onClick={() => void toggle()} />
        <button type="button" className="ui-button player-step" aria-label="快进 5 秒" title="快进 5 秒"
          disabled={!duration} onClick={() => seekBy(PLAYBACK_STEP_SECONDS)}>+5s</button>
      </div>
      <div className="player-timeline">
        <time>{time(at)}</time>
        <input aria-label="录音播放进度" aria-valuetext={time(at) + ' / ' + time(duration)}
          type="range" min={0} max={duration || 1} step={0.1} value={at}
          disabled={!duration} onChange={e => seek(e.currentTarget.valueAsNumber, { fromControl: true })} />
        <time>{duration ? time(duration) : '--:--:--'}</time>
      </div>
      <div className="player-extras">
        {split && <select className="ui-select player-rate" aria-label="回听音源" title="回听音源"
          value={track} onChange={e => switchTrack(e.currentTarget.value)}>
          <option value="mix">混合</option><option value="microphone">麦克风</option><option value="system">系统声音</option>
        </select>}
        <select className="ui-select player-rate" aria-label="播放倍速" title="播放倍速"
          value={String(rate)} onChange={e => updatePreferences({ rate: normalizePlaybackRate(Number(e.currentTarget.value)) })}>
          {PLAYBACK_RATES.map(speed => <option key={speed} value={String(speed)}>{formatPlaybackRate(speed)}</option>)}
        </select>
        <button type="button" className="ui-button player-follow" aria-pressed={followActive}
          data-detached={follow && detached ? 'true' : undefined}
          title={followTitle} aria-label={followTitle} onClick={toggleFollow}>
          {followLabel}
        </button>
      </div>
    </>}
  </div>;
});
