import type { LexiconBook, Term } from '../../protocol/client';
import { checkTerms } from './lexicon';

export const groupEntries = (book: LexiconBook, name: string | null) =>
  (name ? book.groups.find(group => group.name === name) : book.universal)?.entries ?? [];

export function withEntries(book: LexiconBook, name: string | null, entries: Term[]): LexiconBook {
  if (!name) return { ...book, universal: { ...book.universal, entries } };
  if (!book.groups.some(group => group.name === name)) throw new Error('专题不存在，请重新选择。');
  return { ...book, groups: book.groups.map(group => group.name === name ? { ...group, entries } : group) };
}

export function bookSize(book: LexiconBook) {
  return book.groups.reduce((total, group) => total + group.entries.length, book.universal.entries.length);
}

export function promptUsage(book: LexiconBook) {
  const entries = book.active_group ? [...book.universal.entries, ...groupEntries(book, book.active_group)] : book.universal.entries;
  const words = [...new Set(entries.map(entry => entry.standard.trim()).filter(Boolean))];
  const bytes = new TextEncoder().encode(words.join(', ')).length;
  return { words: words.length, bytes, over: words.length > 64 || bytes > 512 };
}

export function checkName(book: LexiconBook, name: string, current?: string) {
  if (!name || name.trim() !== name || [...name].length > 32 || /[\p{Cc}\p{Cs}\u2028\u2029]/u.test(name))
    throw new Error('专题名称限 1 至 32 字，不能换行。');
  if (name === '通用' || name === '通用词库' ||
      book.groups.some(group => group.name !== current && group.name.toLowerCase() === name.toLowerCase()))
    throw new Error('专题名称重复，请换一个名称。');
}

export function cleanBook(book: LexiconBook, checkBudget = true): LexiconBook {
  const cues = book.cues?.map(cue => cue.trim()) ?? [];
  if (cues.length > 32) throw new Error('最多设置 32 个场景词。');
  cues.forEach((cue, i) => {
    if ([...cue].length > 32 || /[\p{Cc}\p{Cs}<>|,，→\u2028\u2029]/u.test(cue) ||
        (cue.match(/[\p{L}\p{N}]/gu)?.length ?? 0) < 2 || cues.indexOf(cue) !== i)
      throw new Error('第 ' + (i + 1) + ' 个场景词无效或重复。请用 2 至 32 字，至少含两个文字或数字。');
  });
  if (book.groups.length > 32) throw new Error('最多可建 32 个专题词库。');
  if (bookSize(book) > 1000) throw new Error('通用和所有专题词库合计最多 1000 条。');
  if (book.active_group !== null && !book.groups.some(g => g.name === book.active_group))
    throw new Error('请选择已有专题，或只用通用词库。');
  const trim = (list: Term[]) => list.map(t => ({ alias: t.alias.trim(), standard: t.standard.trim() }));
  const universal = { ...book.universal, entries: trim(book.universal.entries) };
  checkTerms(universal.entries);
  const names = new Set<string>();
  const groups = book.groups.map((group, i) => {
    const name = group.name;
    checkName(book, name, name);
    if (names.has(name)) throw new Error('专题名称重复。');
    names.add(name);
    const entries = trim(group.entries);
    try {
      checkTerms(entries);
    } catch (reason) {
      throw new Error('第 ' + (i + 1) + ' 个专题中，' + (reason as Error).message);
    }
    try {
      checkTerms([...universal.entries, ...entries]);
    } catch (reason) {
      throw new Error('通用词库与第 ' + (i + 1) + ' 个专题合并后，' + (reason as Error).message +
        '（通用词库有 ' + universal.entries.length + ' 行）');
    }
    return { name, entries };
  });
  const result = { ...book, universal, groups, cues: cues.length ? cues : undefined };
  if (checkBudget && universal.hints && promptUsage(result).over) throw new Error('提示词超出限额，请精简或关闭识别提示。');
  return result;
}

export function exportBook(book: LexiconBook) {
  const { universal, active_group, groups, cues } = cleanBook(book);
  return JSON.stringify({ format: 'yanchuan-lexicon', version: cues ? 2 : 1, universal, active_group, groups, cues }, null, 2) + '\n';
}

// Backups carry no local edit revision. Install them as a draft based on the
// revision seen in this window, so a later save still detects stale content.
export function restoreBook(text: string, revision: number): LexiconBook {
  const fail = () => { throw new Error('词库备份格式无效，请选择言川导出的完整 JSON 文件。'); };
  let value: unknown;
  try { value = JSON.parse(text.replace(/^\uFEFF/, '')); } catch { return fail(); }
  function keys(v: unknown, allowed: string[]): v is Record<string, unknown> {
    return !!v && typeof v === 'object' && !Array.isArray(v) && Object.keys(v).every(k => allowed.includes(k));
  }
  function entries(v: unknown): v is Term[] {
    return Array.isArray(v) && v.every(t => keys(t, ['alias', 'standard']) &&
      typeof t.alias === 'string' && typeof t.standard === 'string');
  }
  if (!keys(value, ['format', 'version', 'universal', 'active_group', 'groups', 'cues']) ||
    value.format !== 'yanchuan-lexicon' || (value.version !== 1 && value.version !== 2) ||
    !(value.active_group === null || typeof value.active_group === 'string') ||
    !Array.isArray(value.groups) || !value.groups.every(g => keys(g, ['name', 'entries']) &&
      typeof g.name === 'string' && entries(g.entries))) return fail();
  let cues: string[] | undefined;
  if (value.version === 2) {
    if (!Array.isArray(value.cues) || !value.cues.length || !value.cues.every(c => typeof c === 'string' && c.trim() === c)) return fail();
    cues = value.cues;
  } else if ('cues' in value) return fail();
  const u = value.universal;
  if (!keys(u, ['enabled', 'hints', 'guarded', 'entries']) || typeof u.enabled !== 'boolean' ||
    typeof u.hints !== 'boolean' || ![true, false, undefined].includes(u.guarded as boolean | undefined) ||
    !entries(u.entries)) return fail();
  const book = {
    revision, universal: { enabled: u.enabled, hints: u.hints, guarded: u.guarded as boolean | undefined, entries: u.entries },
    active_group: value.active_group, groups: value.groups, cues,
  };
  return cleanBook(book);
}
