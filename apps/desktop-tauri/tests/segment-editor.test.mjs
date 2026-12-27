import assert from 'node:assert/strict';
import test from 'node:test';
import { initialCut, mergeTarget, suggestTime, validCut } from '../src/features/corrections/segmentLogic.ts';

const row = { id: 3, start_seconds: 10, end_seconds: 13, source_key: 'live:mic:2', text: '可以。下一项。' };

test('the chosen text boundary wins, otherwise prefer a nearby punctuation mark', () => {
  assert.equal(initialCut(row.text, 1), 1);
  assert.equal(initialCut(row.text, 0), 3);
  assert.equal(initialCut('你好。好的。', 0), 3);
  assert.equal(initialCut(' \r\n😀 ', 0), 0);
  for (const [text, index] of [['😀好', 1], ['甲\r\n乙', 2], ['甲。 ', 2], ['甲乙', 0], ['甲乙', 2]]) {
    assert.equal(validCut(text, index), false);
  }
});

test('silence near the cursor is preferred, uniform or unavailable audio uses text timing', () => {
  const energy = Array(150).fill(50000);
  const expected = { snapped: false, at: 11.286 };
  assert.deepEqual(suggestTime(row, 3, []), expected);
  assert.deepEqual(suggestTime(row, 3, energy), expected);
  energy.fill(0, 118, 130);
  assert.deepEqual(suggestTime(row, 3, energy), expected);
  energy.fill(1, 68, 71);
  assert.deepEqual(suggestTime(row, 3, energy), { snapped: true, at: 11.38 });
});

test('only adjacent, compatible utterances within a summary can merge', () => {
  const next = { ...row, id: 11, start_seconds: 13, end_seconds: 14 };
  const meeting = { entries: [row, next], summaries: [] };
  assert.equal(mergeTarget(meeting, row), next);
  assert.equal(mergeTarget(meeting, next), undefined);
  for (const changed of [{ source_key: 'live:system:2' }, { start_seconds: 12.3 }]) {
    assert.equal(mergeTarget({ ...meeting, entries: [row, { ...next, ...changed }] }, row), undefined);
  }
  assert.equal(mergeTarget({ ...meeting, summaries: [{ last_entry: 1 }] }, row), undefined);
  assert.equal(mergeTarget({ ...meeting, entries: [row, next, { ...next, id: 12, start_seconds: 12 }] }, row), undefined);
});
