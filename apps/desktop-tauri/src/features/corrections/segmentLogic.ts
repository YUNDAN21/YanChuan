import type { MeetingData, TranscriptEntry } from '../../protocol/types';

export function validCut(text: string, offset: number) {
  return Number.isInteger(offset) && offset > 0 && offset < text.length &&
    !(text[offset - 1] === '\r' && text[offset] === '\n') && !/[\uDC00-\uDFFF]/.test(text[offset]) &&
    !!text.slice(0, offset).trim() && !!text.slice(offset).trim();
}

export function initialCut(text: string, cursor: number) {
  if (validCut(text, cursor)) return cursor;
  const start = text.search(/\S/), end = text.trimEnd().length;
  let candidate = 0, score = Infinity;
  for (let i = start + 1; i < end; i++) {
    const cost = Math.abs(i / text.length - 0.5) + (/[。！？；.!?]/.test(text[i - 1]) ? 0 : /[，、,]/.test(text[i - 1]) ? 0.15 : 0.35);
    if (cost < score && validCut(text, i)) { candidate = i; score = cost; }
  }
  return candidate;
}

// The waveform is 20 ms per frame. Only snap to a local dip in energy.
// Quiet recordings and uninterrupted speech keep the text-based estimate.
export function suggestTime(row: TranscriptEntry, offset: number, energy: number[]) {
  const duration = row.end_seconds - row.start_seconds;
  const fraction = [...row.text.slice(0, offset)].length / Math.max(1, [...row.text].length);
  const target = Math.max(0.06, Math.min(duration - 0.06, duration * fraction));
  const radius = Math.min(0.5, duration * 0.2, target * 0.6, (duration - target) * 0.6);
  const candidates: { t: number; power: number }[] = [];
  for (let i = 1; i < energy.length - 1; i++) {
    const t = i / 50;
    if (t >= 0.06 && t <= duration - 0.06 && Math.abs(t - target) <= radius) {
      candidates.push({ t, power: (energy[i - 1] + energy[i] + energy[i + 1]) / 3 });
    }
  }
  const average = candidates.reduce((sum, item) => sum + item.power, 0) / Math.max(1, candidates.length);
  let best = Infinity, at = target;
  for (const { t, power } of candidates) {
    if (average <= 1 || power > average * 0.15) continue;
    const cost = Math.log1p(power) + 2 * Math.abs(t - target) / radius;
    if (cost < best) { best = cost; at = t; }
  }
  return { at: Math.round((row.start_seconds + at) * 1000) / 1000, snapped: Number.isFinite(best) };
}

export function mergeTarget(meeting: MeetingData, row: TranscriptEntry) {
  const rows = meeting.entries;
  const pos = rows.findIndex(e => e.id === row.id);
  if (pos < 0) return;
  const next = rows[pos + 1];
  if (!next) return;
  const source = (e: TranscriptEntry) => meeting.speakers?.sources?.[e.id] ??
    (e.source_key.startsWith('live:mic:') ? 'microphone' : e.source_key.startsWith('live:system:') ? 'system' : 'mixed');
  if (source(row) !== source(next) || next.start_seconds + 0.025 < row.end_seconds ||
      next.end_seconds <= row.end_seconds || meeting.summaries.some(s => s.last_entry === pos + 1)) return;
  const order = (a: TranscriptEntry, b: TranscriptEntry) => a.start_seconds - b.start_seconds || a.id - b.id;
  return rows.some(e => order(e, row) > 0 && order(e, next) < 0) ? undefined : next;
}
