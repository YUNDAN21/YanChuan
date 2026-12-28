import assert from 'node:assert/strict';
import test from 'node:test';
import { reviewedNames, speakerChoices, speakerPalette, speakerStyle } from '../src/features/speakers/speakers.ts';
import {
  extendSpeakerPalette,
  hasVoicePanelDraft,
  speakerChoiceTone,
  speakerGroupTone,
  voiceLibraryBadge,
  voiceModelBadge,
} from '../src/features/speakers/speakerDisplay.ts';

test('voice status badges map each runtime/model state to semantic tones', () => {
  assert.deepEqual(voiceModelBadge({ runtime_ready: false, full: true, ready: true }), { text: '缺少识别组件', state: 'error' });
  assert.deepEqual(voiceModelBadge({ runtime_ready: true, full: true, ready: true }), { text: '模型已就绪', state: 'ready' });
  assert.deepEqual(voiceModelBadge({ runtime_ready: true, full: false, ready: true }), { text: '仅支持实时识别', state: 'warning' });
  assert.deepEqual(voiceModelBadge({ runtime_ready: true, full: false, ready: false }), { text: '缺少模型', state: 'warning' });

  assert.deepEqual(voiceLibraryBadge(undefined, ''), { text: '读取中…', state: 'muted' });
  assert.deepEqual(voiceLibraryBadge(undefined, '连接失败'), { text: '无法读取声纹库', state: 'error' });
  assert.deepEqual(voiceLibraryBadge({ enabled: false, runtime_ready: true, ready: true }), { text: '声纹识别已关闭', state: 'muted' });
  assert.deepEqual(voiceLibraryBadge({ enabled: true, runtime_ready: false, ready: true }), { text: '缺少声纹识别组件', state: 'error' });
  assert.deepEqual(voiceLibraryBadge({ enabled: true, runtime_ready: true, ready: false }), { text: '缺少模型', state: 'warning' });
  assert.deepEqual(voiceLibraryBadge({ enabled: true, runtime_ready: true, ready: true }), { text: '声纹识别已开启', state: 'ready' });
});

test('quick choices and reviewed groups share exact transcript tones', () => {
  const speakers = {
    settings: { revision: 1, participants: ['小周', '小王'], bindings: { 2: '小周' }, overrides: {} },
    turns: { 1: 2, 2: 0, 3: 4, 4: 0 },
    labels: {
      2: { reviewed: true, group: 5, name: '林然', manual: false, suggestion: '' },
      4: { reviewed: true, group: 3, name: '', manual: false, suggestion: '' },
    },
  };
  const palette = speakerPalette(speakers);
  const choices = speakerChoices(speakers);
  const zhou = choices.find(item => item.name === '小周');
  const lin = choices.find(item => item.name === '林然');
  const anonReviewed = choices.find(item => !item.name && item.group === 3);
  const anonOriginal = choices.find(item => !item.name && item.group === 4);

  assert.equal(speakerChoiceTone(zhou, palette), speakerStyle(speakers, 1, palette).tone);
  assert.equal(speakerChoiceTone(lin, palette), speakerStyle(speakers, 2, palette).tone);
  assert.equal(speakerChoiceTone(anonReviewed, palette), speakerStyle(speakers, 4, palette).tone);
  assert.equal(speakerChoiceTone(anonOriginal, palette), speakerStyle(speakers, 3, palette).tone);

  const reviewed = reviewedNames(speakers);
  assert.equal(speakerGroupTone(5, reviewed.get(5), palette), speakerStyle(speakers, 2, palette).tone);
  assert.equal(speakerGroupTone(3, reviewed.get(3), palette), speakerStyle(speakers, 4, palette).tone);

  const extended = extendSpeakerPalette(palette, ['小周', '陈工']);
  assert.equal(extended.get('小周'), palette.get('小周'));
  assert.equal(extended.get('陈工'), palette.size % 6);
});

test('voice panel draft detection protects edits and delete confirmation from backdrop close', () => {
  const reviewed = new Map([[1, '林然']]);
  const people = [{ id: 'p1', name: '小周' }];
  assert.equal(hasVoicePanelDraft({ excludedCount: 0, removeId: '', names: {}, reviewedNames: reviewed, people }), false);
  assert.equal(hasVoicePanelDraft({ excludedCount: 0, removeId: '', names: { 'group:1:1': '林然', p1: '小周' }, reviewedNames: reviewed, people }), false);
  assert.equal(hasVoicePanelDraft({ excludedCount: 1, removeId: '', names: {}, reviewedNames: reviewed, people }), true);
  assert.equal(hasVoicePanelDraft({ excludedCount: 0, removeId: 'p1', names: {}, reviewedNames: reviewed, people }), true);
  assert.equal(hasVoicePanelDraft({ excludedCount: 0, removeId: '', names: { 'group:1:1': '新姓名' }, reviewedNames: reviewed, people }), true);
  assert.equal(hasVoicePanelDraft({ excludedCount: 0, removeId: '', names: { p1: '周工' }, reviewedNames: reviewed, people }), true);
});
