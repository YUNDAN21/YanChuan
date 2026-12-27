import assert from 'node:assert/strict';
import test from 'node:test';
import {
  CAPTION_FONT_MAX,
  CAPTION_FONT_MIN,
  CAPTION_PREFS_KEY,
  DEFAULT_CAPTION_PREFS,
  captionFontShortcut,
  captionSizes,
  captionSplitWidth,
  loadCaptionPrefs,
  normalizeCaptionPrefs,
  saveCaptionPrefs,
  stepCaptionFontSize,
} from '../src/captionPrefs.ts';

test('normalizeCaptionPrefs validates fields, clamps stepped font size, and strips extra keys', () => {
  assert.deepEqual(normalizeCaptionPrefs(null), DEFAULT_CAPTION_PREFS);
  assert.deepEqual(normalizeCaptionPrefs(['bad']), DEFAULT_CAPTION_PREFS);
  assert.deepEqual(normalizeCaptionPrefs({
    source: 'both',
    language: 'ja',
    fontSize: 31,
    backdrop: 'dark',
    api_key: 'should-not-persist',
  }), {
    source: 'both',
    language: 'ja',
    fontSize: 32,
    backdrop: 'dark',
  });
  assert.deepEqual(normalizeCaptionPrefs({
    source: 'invalid',
    language: 'fr',
    fontSize: Number.NaN,
    backdrop: 'solid',
  }), DEFAULT_CAPTION_PREFS);
  assert.equal(normalizeCaptionPrefs({ fontSize: 5 }).fontSize, CAPTION_FONT_MIN);
  assert.equal(normalizeCaptionPrefs({ fontSize: 120 }).fontSize, CAPTION_FONT_MAX);
});

test('loadCaptionPrefs and saveCaptionPrefs persist only validated preferences safely', () => {
  const store = new Map();
  const storage = {
    getItem: key => store.get(key) ?? null,
    setItem: (key, value) => { store.set(key, value); },
  };
  assert.deepEqual(loadCaptionPrefs(storage), DEFAULT_CAPTION_PREFS);
  const saved = saveCaptionPrefs({
    source: 'microphone',
    language: 'en',
    fontSize: 30,
    backdrop: 'dark',
    ...{ secret: 'x' },
  }, storage);
  assert.deepEqual(saved, { source: 'microphone', language: 'en', fontSize: 30, backdrop: 'dark' });
  assert.equal(store.get(CAPTION_PREFS_KEY)?.includes('secret'), false);
  assert.deepEqual(loadCaptionPrefs(storage), saved);

  store.set(CAPTION_PREFS_KEY, '{corrupt json');
  assert.deepEqual(loadCaptionPrefs(storage), DEFAULT_CAPTION_PREFS);

  const failingStorage = {
    getItem: () => { throw new Error('blocked'); },
    setItem: () => { throw new Error('quota'); },
  };
  assert.deepEqual(loadCaptionPrefs(failingStorage), DEFAULT_CAPTION_PREFS);
  assert.deepEqual(saveCaptionPrefs(saved, failingStorage), saved);
  assert.deepEqual(loadCaptionPrefs(null), DEFAULT_CAPTION_PREFS);
});

test('font stepping, size scaling, split widths, and keyboard shortcuts stay consistent', () => {
  assert.equal(stepCaptionFontSize(CAPTION_FONT_MIN, -2), CAPTION_FONT_MIN);
  assert.equal(stepCaptionFontSize(CAPTION_FONT_MAX, 2), CAPTION_FONT_MAX);
  assert.equal(stepCaptionFontSize(26, 2), 28);
  assert.deepEqual(captionSizes(26), { compact: 26, history: 24, translation: 22 });
  assert.deepEqual(captionSizes(18), { compact: 18, history: 16, translation: 15 });

  assert.equal(captionSplitWidth(780, false, 'none'), 740);
  assert.equal(captionSplitWidth(780, false, 'dark'), 704);
  assert.equal(captionSplitWidth(780, true, 'none'), 632);
  assert.equal(captionSplitWidth(780, true, 'dark'), 604);
  assert.equal(captionSplitWidth(80, true, 'dark'), 40);

  assert.equal(captionFontShortcut({ key: '=', ctrlKey: true, metaKey: false, altKey: false }), 'increase');
  assert.equal(captionFontShortcut({ key: '+', ctrlKey: true, metaKey: false, altKey: false }), 'increase');
  assert.equal(captionFontShortcut({ key: '-', ctrlKey: true, metaKey: false, altKey: false }), 'decrease');
  assert.equal(captionFontShortcut({ key: '0', ctrlKey: true, metaKey: false, altKey: false }), 'reset');
  assert.equal(captionFontShortcut({ key: '+', ctrlKey: false, metaKey: false, altKey: false }), null);
  assert.equal(captionFontShortcut({ key: '+', ctrlKey: true, metaKey: false, altKey: true }), null);
});
