import { speakerIdentity } from '../speakers/speakers.ts';
import type { Speakers, TranscriptEntry } from '../../protocol/types';

export interface KeywordMatch {
  start: number;
  end: number;
}

export interface HighlightSegment {
  text: string;
  matchIndex: number;
}

export interface TranscriptMatch {
  entryId: number;
  matchIndex: number;
  start: number;
  end: number;
}

export interface SpeakerFilterOption {
  key: string;
  label: string;
  count: number;
}

export interface TranscriptSearchResult {
  entries: TranscriptEntry[];
  matches: TranscriptMatch[];
  entryMatchOffsets: Map<number, number>;
  activeQuery: string;
}

export interface SearchShortcutContext {
  view: string;
  ctrlOrMeta: boolean;
  altKey: boolean;
  shiftKey: boolean;
  key: string;
  defaultPrevented: boolean;
  hasOpenModal: boolean;
  drawerOpen: boolean;
  isEditableTarget: boolean;
  isTranscriptSearchInput: boolean;
}

export function findKeywordMatches(text: string, query: string): KeywordMatch[] {
  const needle = query.trim().toLowerCase();
  if (!needle || !text) return [];
  const lower = text.toLowerCase();
  const matches: KeywordMatch[] = [];
  if (lower.length === text.length) {
    let from = 0;
    while (from <= lower.length - needle.length) {
      const index = lower.indexOf(needle, from);
      if (index < 0) break;
      matches.push({ start: index, end: index + needle.length });
      from = index + needle.length;
    }
    return matches;
  }
  // Safe fallback when Unicode case folding changes UTF-16 length.
  const offsets: number[] = [];
  let folded = '';
  for (let i = 0; i < text.length; i++) {
    const chunk = text[i].toLowerCase();
    for (let j = 0; j < chunk.length; j++) offsets.push(i);
    folded += chunk;
  }
  offsets.push(text.length);
  let from = 0;
  while (from <= folded.length - needle.length) {
    const index = folded.indexOf(needle, from);
    if (index < 0) break;
    const start = offsets[index];
    const end = offsets[index + needle.length];
    if (end > start) matches.push({ start, end });
    from = index + needle.length;
  }
  return matches;
}

export function splitHighlightSegments(text: string, query: string): HighlightSegment[] {
  const matches = findKeywordMatches(text, query);
  if (!matches.length) return [{ text, matchIndex: -1 }];
  const segments: HighlightSegment[] = [];
  let cursor = 0;
  matches.forEach((match, matchIndex) => {
    if (match.start > cursor) segments.push({ text: text.slice(cursor, match.start), matchIndex: -1 });
    segments.push({ text: text.slice(match.start, match.end), matchIndex });
    cursor = match.end;
  });
  if (cursor < text.length) segments.push({ text: text.slice(cursor), matchIndex: -1 });
  return segments;
}

export function entrySpeakerIdentity(
  speakers: Speakers | undefined,
  id: number,
): { key: string; label: string; group?: number; reviewed?: boolean } | null {
  if (!speakers || speakers.turns[id] === undefined) return null;
  const { group, reviewed, person, key, label } = speakerIdentity(speakers, id);
  if (person) return { key, label };
  if (!group) {
    return { key: 'unassigned', label: '未区分' };
  }
  return {
    key, label,
    group,
    reviewed,
  };
}

export function collectSpeakerFilters(
  entries: readonly TranscriptEntry[],
  speakers: Speakers | undefined,
): SpeakerFilterOption[] {
  if (!speakers || !entries.length) return [];
  const items = new Map<string, { key: string; label: string; count: number; group?: number; reviewed?: boolean }>();
  for (const entry of entries) {
    const identity = entrySpeakerIdentity(speakers, entry.id);
    if (!identity) continue;
    const existing = items.get(identity.key);
    if (existing) existing.count++;
    else items.set(identity.key, { ...identity, count: 1 });
  }
  const options: SpeakerFilterOption[] = [];
  let unassignedOption: SpeakerFilterOption | undefined;
  for (const item of items.values()) {
    if (item.key === 'unassigned') {
      unassignedOption = { key: item.key, label: item.label, count: item.count };
      continue;
    }
    let label = item.label;
    if (item.group !== undefined) {
      const siblingKey = (item.reviewed ? 'group:' : 'review:') + item.group;
      if (items.has(siblingKey)) label += item.reviewed ? ' · 会后分组' : ' · 原分组';
    }
    options.push({ key: item.key, label, count: item.count });
  }
  if (unassignedOption) options.push(unassignedOption);
  return options;
}

export function filterTranscriptEntries(
  entries: readonly TranscriptEntry[],
  speakers: Speakers | undefined,
  query: string,
  speakerKey: string,
): TranscriptSearchResult {
  const activeQuery = query.trim();
  const filtered: TranscriptEntry[] = [];
  const matches: TranscriptMatch[] = [];
  const entryMatchOffsets = new Map<number, number>();
  for (const entry of entries) {
    if (speakerKey) {
      const identity = entrySpeakerIdentity(speakers, entry.id);
      if (identity?.key !== speakerKey) continue;
    }
    if (activeQuery) {
      const hits = findKeywordMatches(entry.text, activeQuery);
      if (!hits.length) continue;
      entryMatchOffsets.set(entry.id, matches.length);
      hits.forEach((hit, matchIndex) => {
        matches.push({ entryId: entry.id, matchIndex, start: hit.start, end: hit.end });
      });
    }
    filtered.push(entry);
  }
  return { entries: filtered, matches, entryMatchOffsets, activeQuery };
}

export function stepMatchIndex(current: number, total: number, delta: 1 | -1): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) return delta > 0 ? 0 : total - 1;
  return (current + delta + total) % total;
}

export function shouldCaptureSearchShortcut(context: SearchShortcutContext): boolean {
  if (context.view !== 'meeting') return false;
  if (!context.ctrlOrMeta || context.altKey || context.shiftKey) return false;
  if (context.key.toLowerCase() !== 'f') return false;
  if (context.defaultPrevented || context.hasOpenModal || context.drawerOpen) return false;
  if (context.isEditableTarget && !context.isTranscriptSearchInput) return false;
  return true;
}
