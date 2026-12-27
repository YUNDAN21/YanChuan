import type { Term } from '../../protocol/client';

export interface IndexedTerm {
  index: number;
  entry: Term;
}

export function filterLexiconEntries(
  entries: readonly Term[],
  query: string,
  pinned?: ReadonlySet<number>,
): IndexedTerm[] {
  const needle = query.trim().toLocaleLowerCase();
  const result: IndexedTerm[] = [];
  for (let index = 0; index < entries.length; index++) {
    const entry = entries[index];
    if (!needle || pinned?.has(index) ||
      entry.alias.toLocaleLowerCase().includes(needle) ||
      entry.standard.toLocaleLowerCase().includes(needle)) {
      result.push({ index, entry });
    }
  }
  return result;
}

export function clampLexiconPage(page: number, totalItems: number, pageSize: number): number {
  const pages = Math.max(1, Math.ceil(totalItems / pageSize));
  return Math.max(0, Math.min(page, pages - 1));
}

export function paginateLexiconEntries<T>(items: readonly T[], page: number, pageSize: number): {
  page: number;
  pages: number;
  items: T[];
} {
  const pages = Math.max(1, Math.ceil(items.length / pageSize));
  const current = clampLexiconPage(page, items.length, pageSize);
  return {
    page: current,
    pages,
    items: items.slice(current * pageSize, (current + 1) * pageSize),
  };
}

export function shiftPinnedOnInsert(pinned: ReadonlySet<number>, insertIndex: number): Set<number> {
  const next = new Set<number>([insertIndex]);
  for (const index of pinned) {
    next.add(index >= insertIndex ? index + 1 : index);
  }
  return next;
}

export function shiftPinnedOnDelete(pinned: ReadonlySet<number>, deleteIndex: number): Set<number> {
  const next = new Set<number>();
  for (const index of pinned) {
    if (index === deleteIndex) continue;
    next.add(index > deleteIndex ? index - 1 : index);
  }
  return next;
}
