import type { Term } from '../../protocol/client';

export async function readTermsFile(file: Blob): Promise<string> {
  if (file.size > 1024 * 1024) throw new Error('词库文件不能超过 1 MB。');
  let text: string;
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
  } catch {
    throw new Error('无法读取词库。请用 UTF-8 编码保存文件。');
  }
  if (text.includes('\0')) throw new Error('文件含无效字符。请确认是 UTF-8 纯文本。');
  if (!text.trim()) throw new Error('文件中没有词条。');
  return text;
}

export function parseTerms(text: string): Term[] {
  const entries: Term[] = [];
  const lines = text.replace(/^\uFEFF/, '').split(/\r\n?|\n/);
  for (const [index, line] of lines.entries()) {
    if (!line.trim()) continue;
    const parts = line.split(/→|->|\t/).map(part => part.trim());
    if (parts.length > 2 || parts.some(part => !part)) {
      throw new Error('导入第 ' + (index + 1) + ' 行格式无效。请写标准词，或用一个箭头分隔易错写法和标准词。');
    }
    entries.push({ alias: parts.length === 2 ? parts[0] : '', standard: parts[parts.length - 1] });
  }
  if (!entries.length) throw new Error('请先输入词条。');
  return entries;
}

export function serializeTerms(entries: Term[], format: 'txt' | 'tsv' = 'txt') {
  const separator = format === 'tsv' ? '\t' : ' → ';
  return entries.map(({ alias, standard }) => (alias ? alias + separator : '') + standard).join('\r\n') + '\r\n';
}

export function checkTerms(entries: Term[]) {
  if (entries.length > 1000) throw new Error('词库最多可保存 1000 条。');
  const seen = new Map<string, number>();
  const standards = new Set(entries.map(entry => entry.standard));
  const valid = (value: string) => value.trim() === value && Array.from(value).length <= 64 &&
    /[\p{L}\p{N}]/u.test(value) && !/[\p{Cc}\p{Cs}<>|,，→\u2028\u2029]/u.test(value);
  entries.forEach(({ alias, standard }, index) => {
    const row = '第 ' + (index + 1) + ' 行';
    if (!valid(standard) || alias && (!valid(alias) || (alias.match(/[\p{L}\p{N}]/gu)?.length ?? 0) < 2)) {
      throw new Error(row + '无效。每项限 64 字，易错写法至少含两个文字或数字，请勿使用逗号、箭头、尖括号或竖线。');
    }
    if (alias && standards.has(alias)) throw new Error(row + '易错写法与标准词冲突。');
    const previous = seen.get(alias || standard);
    if (previous !== undefined) {
      throw new Error(row + '与第 ' + (previous + 1) + ' 行' +
        (entries[previous].standard === standard ? '重复。' : '的易错写法冲突。'));
    }
    seen.set(alias || standard, index);
  });
}
