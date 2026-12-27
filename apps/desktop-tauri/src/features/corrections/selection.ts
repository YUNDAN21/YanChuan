import { useEffect, useState, type RefObject } from 'react';
import type { MeetingData, TranscriptEntry } from '../../protocol/types';

export interface TextTarget {
  meetingId: string;
  entry: TranscriptEntry;
  start: number;
  end: number;
  revision: number;
}

export function targetFor(meeting: MeetingData, entry: TranscriptEntry, start = 0, end = 0): TextTarget {
  return { meetingId: meeting.metadata.id, entry, start, end, revision: meeting.edits?.[entry.id]?.revision ?? 0 };
}

export function hasEdits(meeting?: MeetingData | null) {
  return !!meeting?.edits && Object.values(meeting.edits).some(state => state.changed);
}

// Do not try to align changes outside a user's selection. The two untouched
// sides must match exactly, including punctuation and any previous edits.
export function firstPassSelection(text: string, first: string | undefined, start: number, end: number) {
  if (!first || start < 0 || start >= end || end > text.length) return;
  const prefix = text.slice(0, start), suffix = text.slice(end);
  if (!first.startsWith(prefix) || !first.endsWith(suffix) || first.length <= prefix.length + suffix.length) return;
  const candidate = first.slice(start, first.length - suffix.length);
  if (!candidate || candidate.trim() !== candidate || /[\p{Cc}\p{Cs}\u2028\u2029]/u.test(candidate) ||
      candidate === text.slice(start, end)) return;
  return candidate;
}

// Textareas normalize CRLF to one UTF-16 code unit. Body selections and
// transcript.edit use offsets in the stored string, including both units.
export function storedOffset(text: string, offset: number) {
  let index = 0;
  for (let units = 0; units < offset && index < text.length; units++) {
    index += text[index] === '\r' && text[index + 1] === '\n' ? 2 : 1;
  }
  return index;
}

export function fieldOffset(text: string, offset: number) {
  return text.slice(0, offset).replace(/\r\n/g, '\n').length;
}

export function rangeText(pane: HTMLElement, selection: Selection | null) {
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) return;
  const range = selection.getRangeAt(0).cloneRange();
  if (!pane.contains(range.startContainer) || !pane.contains(range.endContainer)) return;
  const fields = Array.from(pane.querySelectorAll<HTMLElement>('[data-entry-text]')).filter(f=>range.intersectsNode(f));
  if (fields.length !== 1) return null;
  const field = fields[0];
  if (!field.contains(range.startContainer)) range.setStart(field,0);
  if (!field.contains(range.endContainer)) range.setEnd(field,field.childNodes.length);
  const node = range.startContainer;
  const text = field.textContent ?? '';
  const prefix = range.cloneRange();
  prefix.selectNodeContents(field);
  prefix.setEnd(node, range.startOffset);
  const start = prefix.toString().length;
  const value = range.toString();
  if (!value.trim() || text.slice(start, start + value.length) !== value) return null;
  // Range is ordered even for a reverse drag. Offsets are DOM UTF-16 units.
  return { id: Number(field.dataset.entryText), text, start, end: start + value.length };
}

export function useTranscriptSelection(pane: RefObject<HTMLDivElement | null>, meetingId?: string) {
  const [picked, setPicked] = useState<ReturnType<typeof rangeText>>();
  useEffect(() => {
    setPicked(undefined);
    if (!meetingId) return;
    const capture = () => setPicked(pane.current ? rangeText(pane.current, document.getSelection()) : undefined);
    document.addEventListener('selectionchange', capture);
    return () => document.removeEventListener('selectionchange', capture);
  }, [pane, meetingId]);
  return picked;
}
