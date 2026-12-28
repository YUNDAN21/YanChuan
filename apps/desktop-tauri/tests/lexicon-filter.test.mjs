import assert from 'node:assert/strict';
import test from 'node:test';
import {
  clampLexiconPage,
  filterLexiconEntries,
  paginateLexiconEntries,
  shiftPinnedOnDelete,
  shiftPinnedOnInsert,
} from '../src/features/settings/lexiconFilter.ts';

const sample = [
  { alias: '延川字幕', standard: '言川字幕' },
  { alias: '零书', standard: '灵枢' },
  { alias: 'AI labs', standard: 'AI Labs' },
  { alias: '声文', standard: '声纹' },
  { alias: '言传', standard: '言川' },
];

test('filterLexiconEntries preserves original indices and keeps edited pinned rows visible', () => {
  const matched = filterLexiconEntries(sample, ' 言川 ');
  assert.deepEqual(matched.map(item => item.index), [0, 4]);

  const caseInsensitive = filterLexiconEntries(sample, 'ai LABS');
  assert.deepEqual(caseInsensitive.map(item => item.index), [2]);

  // Simulate editing row 4 away from the active query while pinned.
  const edited = sample.map((item, i) => i === 4 ? { alias: '研传', standard: '研川' } : item);
  const stillVisible = filterLexiconEntries(edited, '言川', new Set([4]));
  assert.deepEqual(stillVisible.map(item => item.index), [0, 4]);
  assert.equal(stillVisible[1].entry.standard, '研川');
});

test('pagination and pinned index shifts stay accurate across insert and delete', () => {
  const filtered = filterLexiconEntries(sample, '');
  assert.equal(clampLexiconPage(5, filtered.length, 2), 2);
  const page1 = paginateLexiconEntries(filtered, 1, 2);
  assert.equal(page1.page, 1);
  assert.equal(page1.pages, 3);
  assert.deepEqual(page1.items.map(item => item.index), [2, 3]);

  assert.deepEqual([...shiftPinnedOnInsert(new Set([0, 3]), 0)].sort((a, b) => a - b), [0, 1, 4]);
  assert.deepEqual([...shiftPinnedOnDelete(new Set([0, 2, 4]), 2)].sort((a, b) => a - b), [0, 3]);
  assert.equal(clampLexiconPage(2, 4, 2), 1);
});
