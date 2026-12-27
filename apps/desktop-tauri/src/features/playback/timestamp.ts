import type MarkdownIt from 'markdown-it';
import type { TranscriptEntry } from '../../protocol/types';

type MarkdownEngine = InstanceType<typeof MarkdownIt>;

export interface TimestampMatch {
  text: string;
  start: number;
  end: number;
  seconds: number;
}

const TIMESTAMP_PATTERN = /(?<![A-Za-z0-9:/])(?:\d{1,2}:[0-5]\d:[0-5]\d|\d{1,2}:[0-5]\d)(?![A-Za-z0-9:])/g;

export function parseTimestampSeconds(raw: string): number | null {
  const match = /^(?:(\d{1,2}):)?(\d{1,2}):([0-5]\d)$/.exec(raw.trim());
  if (!match) return null;
  const hasHours = match[1] !== undefined;
  const hours = hasHours ? Number(match[1]) : 0;
  const minutes = Number(match[2]);
  const seconds = Number(match[3]);
  if (hasHours && minutes > 59) return null;
  return hours * 3600 + minutes * 60 + seconds;
}

export function findTimestampMatches(text: string): TimestampMatch[] {
  const matches: TimestampMatch[] = [];
  TIMESTAMP_PATTERN.lastIndex = 0;
  let result: RegExpExecArray | null;
  while ((result = TIMESTAMP_PATTERN.exec(text)) !== null) {
    const raw = result[0];
    const seconds = parseTimestampSeconds(raw);
    if (seconds === null) continue;
    matches.push({ text: raw, start: result.index, end: result.index + raw.length, seconds });
  }
  return matches;
}

export function installTimestampRule(md: MarkdownEngine, afterRule = 'inline') {
  md.core.ruler.after(afterRule, 'timestamps', state => {
    for (const token of state.tokens) {
      if (token.type !== 'inline' || !token.children?.length) continue;
      let linkDepth = 0;
      const next: typeof token.children = [];
      for (const child of token.children) {
        if (child.type === 'link_open') {
          linkDepth++;
          next.push(child);
          continue;
        }
        if (child.type === 'link_close') {
          linkDepth = Math.max(0, linkDepth - 1);
          next.push(child);
          continue;
        }
        if (child.type !== 'text' || linkDepth > 0 || !child.content) {
          next.push(child);
          continue;
        }
        const matches = findTimestampMatches(child.content);
        if (!matches.length) {
          next.push(child);
          continue;
        }
        let cursor = 0;
        for (const match of matches) {
          if (match.start > cursor) {
            const textToken = new state.Token('text', '', 0);
            textToken.content = child.content.slice(cursor, match.start);
            next.push(textToken);
          }
          const stampToken = new state.Token('timestamp', '', 0);
          stampToken.content = match.text;
          stampToken.meta = { seconds: match.seconds };
          next.push(stampToken);
          cursor = match.end;
        }
        if (cursor < child.content.length) {
          const tailToken = new state.Token('text', '', 0);
          tailToken.content = child.content.slice(cursor);
          next.push(tailToken);
        }
      }
      token.children = next;
    }
  });
  md.renderer.rules.timestamp = (tokens, index, _options, env) => {
    const token = tokens[index];
    const label = md.utils.escapeHtml(token.content);
    const seconds = (token.meta as { seconds?: number } | undefined)?.seconds;
    if ((env as { interactiveTimestamps?: boolean } | undefined)?.interactiveTimestamps &&
      typeof seconds === 'number' && Number.isFinite(seconds)) {
      return '<button type="button" class="timestamp timestamp-button" data-timestamp-seconds="' +
        seconds + '" title="跳转到 ' + label + '" aria-label="跳转到转写 ' + label + '">' + label + '</button>';
    }
    return '<span class="timestamp timestamp-static">' + label + '</span>';
  };
}

export function findEntryForTime(entries: readonly TranscriptEntry[], seconds: number): TranscriptEntry | undefined {
  if (!entries.length || !Number.isFinite(seconds)) return undefined;
  const target = Math.max(0, seconds);
  let left = 0;
  let right = entries.length;
  while (left < right) {
    const mid = (left + right) >>> 1;
    if (entries[mid].start_seconds <= target) left = mid + 1;
    else right = mid;
  }
  if (left === 0) return entries[0];
  const previous = entries[left - 1];
  if (target < previous.end_seconds) return previous;
  const next = entries[left];
  if (!next) return previous;
  return target - previous.end_seconds <= next.start_seconds - target ? previous : next;
}
