import type { TranscriptEntry } from '../../protocol/types';

export const PLAYBACK_RATES = [0.75, 1, 1.25, 1.5, 2] as const;
export const PLAYBACK_STEP_SECONDS = 5;
export const PLAYBACK_PREFERENCES_KEY = 'yanchuan.playback.preferences';

export interface PlaybackPreferences {
  rate: number;
  follow: boolean;
}

export const DEFAULT_PLAYBACK_PREFERENCES: PlaybackPreferences = {
  rate: 1,
  follow: true,
};

export function normalizePlaybackRate(value: unknown): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return DEFAULT_PLAYBACK_PREFERENCES.rate;
  const matched = PLAYBACK_RATES.find(rate => Math.abs(rate - value) < 1e-6);
  return matched ?? DEFAULT_PLAYBACK_PREFERENCES.rate;
}

export function formatPlaybackRate(rate: number): string {
  return `${normalizePlaybackRate(rate)}×`;
}

export function clampSeekTime(seconds: number, duration: number): number {
  if (!Number.isFinite(seconds)) return 0;
  const nonNegative = Math.max(0, seconds);
  if (Number.isFinite(duration) && duration > 0) return Math.min(nonNegative, duration);
  return nonNegative;
}

export function stepSeekTime(current: number, delta: number, duration: number): number {
  const base = Number.isFinite(current) ? current : 0;
  const step = Number.isFinite(delta) ? delta : 0;
  return clampSeekTime(base + step, duration);
}

export function entryAt(entries: readonly TranscriptEntry[], at: number, track = 'mix'): number | undefined {
  if (!entries.length || !Number.isFinite(at)) return undefined;
  const prefix = track === 'microphone' ? 'live:mic:' : 'live:system:';
  // A long utterance can span a shorter response from the other device.
  let current: TranscriptEntry | undefined;
  for (const row of entries) {
    if (row.start_seconds > at || row.end_seconds <= at || (current && current.start_seconds > row.start_seconds)) continue;
    if (track !== 'mix' && !row.source_key.startsWith(prefix)) continue;
    current = row;
  }
  return current?.id;
}

export function loadPlaybackPreferences(
  storage?: Pick<Storage, 'getItem'> | null,
): PlaybackPreferences {
  try {
    const store = storage === undefined ? globalThis.localStorage : storage;
    const raw = store?.getItem(PLAYBACK_PREFERENCES_KEY);
    if (!raw) return { ...DEFAULT_PLAYBACK_PREFERENCES };
    const parsed = JSON.parse(raw) as Partial<PlaybackPreferences> | null;
    return {
      rate: normalizePlaybackRate(parsed?.rate),
      follow: typeof parsed?.follow === 'boolean' ? parsed.follow : DEFAULT_PLAYBACK_PREFERENCES.follow,
    };
  } catch {
    return { ...DEFAULT_PLAYBACK_PREFERENCES };
  }
}

export function savePlaybackPreferences(
  preferences: PlaybackPreferences,
  storage?: Pick<Storage, 'setItem'> | null,
): void {
  try {
    const store = storage === undefined ? globalThis.localStorage : storage;
    if (!store) return;
    const safe: PlaybackPreferences = {
      rate: normalizePlaybackRate(preferences.rate),
      follow: Boolean(preferences.follow),
    };
    store.setItem(PLAYBACK_PREFERENCES_KEY, JSON.stringify(safe));
  } catch {
    // Ignore restricted or unavailable storage; playback remains usable.
  }
}
