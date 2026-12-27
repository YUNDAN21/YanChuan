import assert from 'node:assert/strict';
import test from 'node:test';
import { captionTail, compact, latestPublisher } from '../src/state/projections.ts';

test('collapsed captions retain only the visible tail, expanded captions recover all rows', () => {
  const units = Array.from({ length: 10000 }, (_, i) => ({ key: String(i), text: '原文', pending: false }));
  const data = { captions: units, translation_units: units, translations: units.map(unit => ({
    ...unit, state: 'ready', target_language: 'en', source_text: unit.text, text: 'translated',
  })) };
  const tail = captionTail(data);
  assert.equal(tail.translations.length, 2);
  assert.deepEqual(tail.captions, units.slice(-2));
  assert.equal(captionTail(data, true).captions.length, 10000);
  const configuration = { captions: { enabled: true, display_mode: 'bilingual', target_language: 'en' } };
  assert.deepEqual(compact({ ...tail, configuration }), ['原文', 'translated']);
  tail.translation_units.at(-1).text = '更正';
  assert.deepEqual(compact({ ...tail, configuration }), ['更正', '未提交翻译']);
});

test('a session reset supersedes queued frames while the previous publish is in flight', async () => {
  const delivered = [];
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const send = latestPublisher(async frame => { delivered.push(frame); await gate; }, assert.fail);
  const first = send({ session: 'A', revision: 1 });
  void send({ session: 'A', revision: 2 });
  void send({ session: 'B', revision: 3 });
  assert.equal(delivered.length, 1);
  release();
  await first;
  assert.deepEqual(delivered.map(frame => frame.session), ['A', 'B']);
});
