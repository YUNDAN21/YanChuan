import assert from 'node:assert/strict';
import test from 'node:test';
import { reviewRows, choiceKey, speakerIdentity, reservedSpeakerName, continuesSpeaker, conflictingAssignment, effectiveGroup, groupName, reviewedNames, speakerChoices, speakerGroups, speakerLabel, speakerPalette, speakerStyle, unassigned } from '../src/features/speakers/speakers.ts';

test('enrollment uses only unambiguous names from the effective review group', () => {
  const s = {
    settings: { bindings: { 1: '外部' }, overrides: { 4: 6 } },
    turns: { 1: 1, 2: 0, 3: 2, 4: 4, 5: 0, 6: 0 },
    labels: {
      1: { reviewed: true, group: 2, name: '已绑定' },
      2: { reviewed: true, group: 2, name: '小周' },
      3: { reviewed: false, group: 2, name: '实时' },
      4: { reviewed: true, group: 2, name: '已移组' },
      5: { reviewed: true, group: 0, manual: true, name: '林然' },
      6: { group: 0, suggestion: '候选' },
      7: { reviewed: true, group: 2, name: '已移除' },
    },
  };
  assert.deepEqual([...reviewedNames(s)], [[2, '小周']]);
  assert.equal(unassigned(s, 2), false);
  assert.equal(unassigned(s, 5), false);
  assert.equal(unassigned(s, 6), true);
  const palette = speakerPalette(s);
  assert.equal(speakerStyle(s, 2, palette).mode, 'auto');
  assert.equal(speakerStyle(s, 5, palette).mode, 'confirmed');
  assert.equal(speakerStyle(s, 6, palette).mode, 'suggested');
  assert.notEqual(speakerStyle(s, 2, palette).tone, speakerStyle(s, 5, palette).tone);
  s.labels[3].reviewed = true;
  assert.equal(reviewedNames(s).get(2), '');
});

test('a binding sharing a number with an unrelated review group never changes its badge', () => {
  const s = {settings: { participants: ['甲', '乙'], bindings: { 1: '甲' }, overrides: {} },
    turns: { 1: 1, 2: 2, 3: 3 }, labels: {
      2: { reviewed: true, group: 1, name: '乙' },
      3: { group: 3, manual: true, name: '乙' },
    }};
  const palette = speakerPalette(s);
  assert.deepEqual(speakerStyle(s, 1, palette), {mode: 'confirmed', tone: 0});
  assert.deepEqual(speakerStyle(s, 2, palette), {mode: 'auto', tone: 1});
  assert.deepEqual(speakerStyle(s, 3, palette), {mode: 'confirmed', tone: 1});
});

test('only group IDs 33 through 64 denote manual speaker groups', () => {
  assert.equal(groupName(0), '未区分');
  assert.equal(groupName(32), '发言人 32');
  assert.equal(groupName(33), '手动分组 1');
  assert.equal(groupName(64), '手动分组 32');
  assert.equal(groupName(65), '发言人 65');
  assert.equal(groupName(101), '发言人 101');
});

test('a later partial review can coexist with all 32 retained groups and a manual assignment', () => {
  const turns = {};
  const labels = {};
  for (let i = 1; i <= 32; i++) {
    turns[i] = i;
    labels[i] = { reviewed: true, group: i };
  }
  turns[33] = 1;
  labels[33] = { reviewed: true, group: 65, suggestion: '乙' };
  const speakers = { turns, labels, settings: { bindings: {}, overrides: {} } };
  assert.deepEqual(effectiveGroup(speakers, 1), { reviewed: true, group: 1 });
  assert.deepEqual(effectiveGroup(speakers, 33), { reviewed: true, group: 65 });
  assert.equal(speakerLabel(speakers, 33), '发言人 65 · 可能是乙');
  speakers.settings.overrides[33] = 64;
  assert.deepEqual(effectiveGroup(speakers, 33), { reviewed: false, group: 64 });
  assert.equal(speakerLabel(speakers, 33), '手动分组 32');
  const originalGroups = speakerGroups(turns, speakers.settings.overrides);
  assert.ok(originalGroups.includes(64));
  assert.ok(!originalGroups.includes(65));
  delete speakers.settings.overrides[33];
  assert.equal(speakerLabel(speakers, 33), '发言人 65 · 可能是乙');
});

test('unassigned entries can choose names and distinct unnamed groups', () => {
  const s = {
    settings: { participants: ['小周', '小王'], bindings: { 2: '小周' }, overrides: {} },
    turns: { 1: 0, 2: 2, 3: 0, 4: 1, 5: 0, 6: 0 },
    labels: {
      1: { reviewed: true, group: 0, suggestion: '待确认' },
      3: { reviewed: true, group: 1 },
      5: { reviewed: true, group: 2, name: '林然' },
      6: { manual: true, group: 0, name: '林然' },
    },
  };
  assert.deepEqual(speakerChoices(s).map(x => x.label),
    ['小周', '林然', '小王', '发言人 1 · 会后分组', '发言人 1 · 原分组']);
  assert.equal(unassigned(s, 1), true);
  s.settings.review_links = { 1: 3 };
  assert.equal(unassigned(s, 1), false);
  assert.equal(speakerLabel(s, 1), '发言人 1');
  assert.equal(speakerChoices(s).find(x => x.group === 1).anchor, 3);
  s.labels[3].group = 4;
  assert.equal(speakerLabel(s, 1), '发言人 4');
  s.labels[1].name = '无关人员';
  assert.equal(speakerChoices(s).some(x => x.name === '无关人员'), false);
});

test('a clip crossing an assigned turn is excluded unless every assignment matches', () => {
  const other = { start: 152.9, name: '甲' };
  const clip = { start: 150.199, end: 155.199, assigned: [other] };
  assert.equal(conflictingAssignment(clip, ''), other);
  assert.equal(conflictingAssignment(clip, '乙'), other);
  assert.equal(conflictingAssignment(clip, ' 甲 '), undefined);
  const moved = { start: 150, name: '' };
  assert.equal(conflictingAssignment({ assigned: [moved] }, ''), moved);
  assert.equal(conflictingAssignment({ assigned: [other, moved] }, '甲'), moved);
  assert.equal(conflictingAssignment({}, '乙'), undefined);
});

test('continuations require an adjacent acoustic link and a consistent current speaker', () => {
  const s = { settings: { bindings: {}, overrides: {} }, labels: {}, turns: { 1: 1, 2: 1, 3: 1 }, continuations: { 2: 1 } };
  assert.equal(continuesSpeaker(s, 1, 2), true);
  assert.equal(continuesSpeaker(s, 2, 3), false);
  assert.equal(continuesSpeaker(s, undefined, 2), false);
  s.labels[2] = { name: '李', manual: true };
  assert.equal(continuesSpeaker(s, 1, 2), false);
  s.labels[1] = { name: '李', manual: false };
  assert.equal(continuesSpeaker(s, 1, 2), true);
  s.labels = { 2: { group: 1, reviewed: true } };
  assert.equal(continuesSpeaker(s, 1, 2), false);
  s.labels = {};
  s.sources = { 1: 'system', 2: 'microphone' };
  assert.equal(continuesSpeaker(s, 1, 2), false);
  s.sources = {};
  s.settings.overrides = { 2: 0 };
  assert.equal(continuesSpeaker(s, 1, 2), false);
});

test('a name resembling a numbered speaker does not hide real groups, and renaming keeps membership', () => {
  const s = {
    settings: { participants: [], bindings: {}, overrides: {}, display_names: {} },
    turns: { 1: 1, 2: 1, 3: 3, 4: 0, 5: 3 },
    labels: { 1: { name: '发言人3', group: 1 }, 5: { name: '发言人3', group: 3, manual: true } },
  };
  assert.deepEqual(speakerChoices(s).map(choiceKey), ['name:发言人3', 'group:1', 'group:3']);
  assert.equal(speakerIdentity(s, 1).key, 'name:发言人3');
  assert.equal(reservedSpeakerName(' 发言人 3 '), true);
  assert.equal(reservedSpeakerName('发言人3'), true);
  s.settings.overrides[1] = 3;
  s.settings.display_names['group:3'] = '小李';
  assert.equal(speakerLabel(s, 1), '小李');
  assert.equal(speakerLabel(s, 3), '小李');
  assert.equal(speakerLabel(s, 2), '发言人 1');
  assert.equal(speakerLabel(s, 4), '未区分');
  assert.equal(speakerLabel(s, 5), '发言人3 ✓');
  assert.equal(speakerIdentity(s, 3).key, 'group:3');
  assert.equal(speakerChoices(s).find(c => choiceKey(c) === 'group:3').label, '小李');
});

test('speaker suggestions are not assignments and names are distinct from review numbers', () => {
  const s = {settings: { participants: [], bindings: {}, overrides: {}, display_names: {
    'name:原名': '小周', 'review:1': '小王', 'group:1': '小李',
  }}, turns: {1: 1, 2: 1, 3: 0, 4: 1}, labels: {
    1: { group: 1, reviewed: true }, 3: { name: '', suggestion: '原名' }, 4: { name: '原名' },
  }};
  assert.deepEqual([1,2,3,4].map(id => speakerIdentity(s,id).key), ['review:1','group:1','','name:原名']);
  assert.deepEqual([1,2,3,4].map(id => speakerLabel(s,id)), ['小王','小李','未区分 · 可能是小周','小周 · 自动']);
  assert.ok(unassigned(s,3));
});

test('review rows count actual members and separate pinned names, moves and aliases', () => {
  const s = {
    settings: { participants: [], overrides: { 5: 1 }, bindings: {}, review_links: { 2: 3 },
      display_names: { 'name:甲': '小张', 'review:2': '小王' } },
    turns: { 1: 1, 2: 1, 3: 1, 4: 1, 5: 1, 6: 1, 7: 1, 8: 1 },
    labels: {
      1: { reviewed: true, group: 1, manual: true, name: '甲', reference: true },
      2: { reviewed: true, group: 1, name: '甲' },
      3: { reviewed: true, group: 2 },
      4: { reviewed: true, group: 1, manual: true, name: '甲', reference: true, group_reference: true },
      5: { reviewed: true, group: 1 },
      6: { reviewed: true, group: 1 },
      7: { reviewed: true, group: 3, manual: true, name: '甲', reference: true },
      8: { reviewed: true, group: 33 },
    },
  };
  const rows = reviewRows(s, Object.keys(s.turns).map(id => ({ id: +id })));
  assert.deepEqual(rows.map(row => [row.group, row.count, row.protectedCount, row.editable?.id, row.anchor]),
    [[1,3,1,4,1],[2,2,0,2,3],[3,1,1,undefined,7],[33,1,0,8,8]]);
  assert.deepEqual([...rows[0].members.values()].map(m => [m.label,m.count]), [['小张',2],['发言人 1',1]]);
  assert.equal(rows[1].members.get('review:2').label, '小王');
  assert.equal(rows[3].members.get('review:33').label, '发言人 33');
});
