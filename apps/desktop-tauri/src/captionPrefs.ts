import type { AudioSource, Language } from './protocol/types';

export type CaptionBackdrop = 'none' | 'dark';

export interface CaptionPrefs {
  source: AudioSource;
  language: Language;
  fontSize: number;
  backdrop: CaptionBackdrop;
}

export const CAPTION_PREFS_KEY = 'yanchuan.caption.prefs.v1';
export const CAPTION_FONT_MIN = 18;
export const CAPTION_FONT_MAX = 40;
export const CAPTION_FONT_STEP = 2;

export const DEFAULT_CAPTION_PREFS: CaptionPrefs = {
  source: 'system',
  language: 'auto',
  fontSize: 26,
  backdrop: 'none',
};

const VALID_SOURCES: readonly AudioSource[] = ['system', 'microphone', 'both'];
const VALID_LANGUAGES: readonly Language[] = ['auto', 'zh', 'ja', 'en'];
const VALID_BACKDROPS: readonly CaptionBackdrop[] = ['none', 'dark'];

export function normalizeFontSize(value: unknown): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return DEFAULT_CAPTION_PREFS.fontSize;
  const clamped = Math.min(CAPTION_FONT_MAX, Math.max(CAPTION_FONT_MIN, value));
  const stepped = Math.round((clamped - CAPTION_FONT_MIN) / CAPTION_FONT_STEP) * CAPTION_FONT_STEP + CAPTION_FONT_MIN;
  return Math.min(CAPTION_FONT_MAX, Math.max(CAPTION_FONT_MIN, stepped));
}

export function stepCaptionFontSize(current: number, delta: number): number {
  return normalizeFontSize(normalizeFontSize(current) + delta);
}

export function normalizeCaptionPrefs(raw: unknown): CaptionPrefs {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { ...DEFAULT_CAPTION_PREFS };
  const record = raw as Record<string, unknown>;
  const source = VALID_SOURCES.includes(record.source as AudioSource)
    ? (record.source as AudioSource)
    : DEFAULT_CAPTION_PREFS.source;
  const language = VALID_LANGUAGES.includes(record.language as Language)
    ? (record.language as Language)
    : DEFAULT_CAPTION_PREFS.language;
  const fontSize = normalizeFontSize(record.fontSize);
  const backdrop = VALID_BACKDROPS.includes(record.backdrop as CaptionBackdrop)
    ? (record.backdrop as CaptionBackdrop)
    : DEFAULT_CAPTION_PREFS.backdrop;
  return { source, language, fontSize, backdrop };
}

function defaultStorage(): Storage | null {
  try {
    return typeof globalThis !== 'undefined' && 'localStorage' in globalThis ? globalThis.localStorage : null;
  } catch {
    return null;
  }
}

export function loadCaptionPrefs(storage?: Pick<Storage, 'getItem'> | null): CaptionPrefs {
  const target = storage === undefined ? defaultStorage() : storage;
  if (!target) return { ...DEFAULT_CAPTION_PREFS };
  try {
    const raw = target.getItem(CAPTION_PREFS_KEY);
    if (!raw) return { ...DEFAULT_CAPTION_PREFS };
    return normalizeCaptionPrefs(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_CAPTION_PREFS };
  }
}

export function saveCaptionPrefs(
  prefs: CaptionPrefs,
  storage?: Pick<Storage, 'setItem'> | null,
): CaptionPrefs {
  const normalized = normalizeCaptionPrefs(prefs);
  const target = storage === undefined ? defaultStorage() : storage;
  if (target) {
    try {
      target.setItem(CAPTION_PREFS_KEY, JSON.stringify(normalized));
    } catch {
      // Ignore unavailable or full storage without disrupting live captions.
    }
  }
  return normalized;
}

export function captionSizes(fontSize: number): { compact: number; history: number; translation: number } {
  const compact = normalizeFontSize(fontSize);
  return {
    compact,
    history: Math.max(16, compact - 2),
    translation: Math.max(15, compact - 4),
  };
}

export function captionSplitWidth(windowWidth: number, expanded: boolean, backdrop: CaptionBackdrop): number {
  const backdropPadding = backdrop === 'dark' ? (expanded ? 28 : 36) : 0;
  return Math.max(40, windowWidth - 40 - (expanded ? 108 : 0) - backdropPadding);
}

export function captionFontShortcut(event: {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
}): 'increase' | 'decrease' | 'reset' | null {
  if ((!event.ctrlKey && !event.metaKey) || event.altKey) return null;
  if (event.key === '+' || event.key === '=' || event.key === 'Add') return 'increase';
  if (event.key === '-' || event.key === '_' || event.key === 'Subtract') return 'decrease';
  if (event.key === '0') return 'reset';
  return null;
}
