import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { participantLabel } from '../src/features/speakers/speakers.ts';

test('an empty roster only promises local grouping with voice matching disabled', () => {
  assert.equal(participantLabel(undefined, true), '参会人');
  assert.equal(participantLabel([], true), '匹配全部声纹');
  assert.equal(participantLabel([], false), '仅按声音分组');
  assert.equal(participantLabel([], undefined), '参会人 · 未填名单');
  assert.equal(participantLabel(['甲', '乙'], true), '仅匹配 2 人');
});

test('the meeting instructions distinguish all profiles, a roster and matching off', () => {
  const readme = readFileSync(new URL('../README.md', import.meta.url), 'utf8');
  assert.match(readme, /启用本机声纹识别后，名单留空时匹配全部已保存的声纹，填写后仅匹配名单内的参会人/);
  assert.match(readme, /关闭后，程序根据本次声音和停顿在本机分组，不跨录音匹配姓名/);
});
