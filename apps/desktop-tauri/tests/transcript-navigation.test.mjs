import test from 'node:test';
import assert from 'node:assert/strict';
import MarkdownIt from 'markdown-it';
import {
  findEntryForTime,
  findTimestampMatches,
  installTimestampRule,
  parseTimestampSeconds,
} from '../src/features/playback/timestamp.ts';
import {
  clampSeekTime,
  DEFAULT_PLAYBACK_PREFERENCES,
  entryAt,
  formatPlaybackRate,
  loadPlaybackPreferences,
  normalizePlaybackRate,
  PLAYBACK_PREFERENCES_KEY,
  PLAYBACK_RATES,
  PLAYBACK_STEP_SECONDS,
  savePlaybackPreferences,
  stepSeekTime,
} from '../src/features/playback/playbackLogic.ts';
import {
  collectSpeakerFilters,
  entrySpeakerIdentity,
  filterTranscriptEntries,
  findKeywordMatches,
  shouldCaptureSearchShortcut,
  splitHighlightSegments,
  stepMatchIndex,
} from '../src/features/playback/transcriptSearch.ts';
import { computeMenuPosition, createViewState } from '../src/state/view.ts';
import {
  chatQuickQuestions,
  usageDescription,
  usageLevel,
  usagePercent,
  usageWarningThreshold,
} from '../src/features/chat/usageLogic.ts';

function makeEntry(id, start, end, text) {
  return { id, source_key: `k-${id}`, start_seconds: start, end_seconds: end, text };
}

test('timestamp parsing handles mm:ss, hh:mm:ss and rejects invalid formats', () => {
  assert.equal(parseTimestampSeconds('00:00'), 0);
  assert.equal(parseTimestampSeconds('01:23'), 83);
  assert.equal(parseTimestampSeconds('5:09'), 309);
  assert.equal(parseTimestampSeconds('65:10'), 3910);
  assert.equal(parseTimestampSeconds('00:00:04'), 4);
  assert.equal(parseTimestampSeconds('1:02:03'), 3723);
  assert.equal(parseTimestampSeconds('24:00:01'), 86401);
  assert.equal(parseTimestampSeconds('12:60'), null);
  assert.equal(parseTimestampSeconds('1:60:00'), null);
  assert.equal(parseTimestampSeconds('12:34:56:78'), null);
  assert.equal(parseTimestampSeconds('not-a-time'), null);
});

test('findTimestampMatches skips ISO timestamps, ratios and malformed sequences', () => {
  const text = '见（00:00:04 — 01:23），跳过 2026-12-08T23:30:00Z、16:9、12:99、12:34:56:78 和 v1:02:03。';
  const matches = findTimestampMatches(text);
  assert.deepEqual(matches.map(m => [m.text, m.seconds]), [
    ['00:00:04', 4],
    ['01:23', 83],
  ]);
});

test('markdown timestamp plugin renders interactive buttons or static spans without touching links or code', () => {
  const md = new MarkdownIt({ html: false, linkify: true, typographer: false });
  installTimestampRule(md, 'inline');

  const source = [
    '结论见 01:23 和 00:05:10。',
    '链接 [01:23 查看](https://example.com/02:30) 与 [**04:05**](https://example.com) 及 https://example.com/06:07。',
    '代码 `07:08` 不转换。',
    '```text\n09:10\n```',
  ].join('\n\n');

  const interactive = md.render(source, { interactiveTimestamps: true });
  assert.match(interactive, /<button type="button" class="timestamp timestamp-button" data-timestamp-seconds="83"[^>]*>01:23<\/button>/);
  assert.match(interactive, /<button type="button" class="timestamp timestamp-button" data-timestamp-seconds="310"[^>]*>00:05:10<\/button>/);
  assert.equal((interactive.match(/class="timestamp timestamp-button"/g) ?? []).length, 2);
  assert.match(interactive, /<a href="https:\/\/example\.com\/02:30">01:23 查看<\/a>/);
  assert.match(interactive, /<a href="https:\/\/example\.com"><strong>04:05<\/strong><\/a>/);
  assert.match(interactive, /<code>07:08<\/code>/);
  assert.match(interactive, /<pre><code class="language-text">09:10\n<\/code><\/pre>/);

  const nonInteractive = md.render(source, { interactiveTimestamps: false });
  assert.equal((nonInteractive.match(/timestamp-button/g) ?? []).length, 0);
  assert.equal((nonInteractive.match(/class="timestamp timestamp-static"/g) ?? []).length, 2);
});

test('findEntryForTime resolves containment, boundaries, gaps and empty lists', () => {
  assert.equal(findEntryForTime([], 10), undefined);
  const entries = [
    makeEntry(1, 10, 15, '第一句'),
    makeEntry(2, 20, 25, '第二句'),
    makeEntry(3, 25, 32, '第三句'),
  ];
  assert.equal(findEntryForTime(entries, 0)?.id, 1);
  assert.equal(findEntryForTime(entries, 12)?.id, 1);
  assert.equal(findEntryForTime(entries, 16)?.id, 1);
  assert.equal(findEntryForTime(entries, 19)?.id, 2);
  assert.equal(findEntryForTime(entries, 25)?.id, 3);
  assert.equal(findEntryForTime(entries, 999)?.id, 3);
  assert.equal(findEntryForTime(entries, Number.NaN), undefined);
});

test('playback logic normalizes rates, clamps steps and persists non-sensitive preferences', () => {
  assert.deepEqual([...PLAYBACK_RATES], [0.75, 1, 1.25, 1.5, 2]);
  assert.equal(PLAYBACK_STEP_SECONDS, 5);
  assert.equal(normalizePlaybackRate(1.5), 1.5);
  assert.equal(normalizePlaybackRate(9), 1);
  assert.equal(normalizePlaybackRate('1.25'), 1);
  assert.equal(formatPlaybackRate(1.25), '1.25×');

  assert.equal(clampSeekTime(-4, 120), 0);
  assert.equal(clampSeekTime(150, 120), 120);
  assert.equal(clampSeekTime(42, 0), 42);
  assert.equal(stepSeekTime(3, -5, 60), 0);
  assert.equal(stepSeekTime(58, 5, 60), 60);
  assert.equal(stepSeekTime(12, 5, 60), 17);

  const entries = [makeEntry(1, 0, 5, 'a'), makeEntry(2, 6, 10, 'b')];
  assert.equal(entryAt(entries, 2), 1);
  assert.equal(entryAt(entries, 5.5), undefined);
  assert.equal(entryAt(entries, 6), 2);

  const store = new Map();
  const mockStorage = {
    getItem: key => store.get(key) ?? null,
    setItem: (key, value) => store.set(key, value),
  };
  assert.deepEqual(loadPlaybackPreferences(mockStorage), DEFAULT_PLAYBACK_PREFERENCES);
  savePlaybackPreferences({ rate: 1.5, follow: false }, mockStorage);
  assert.deepEqual(loadPlaybackPreferences(mockStorage), { rate: 1.5, follow: false });

  store.set(PLAYBACK_PREFERENCES_KEY, '{invalid-json');
  assert.deepEqual(loadPlaybackPreferences(mockStorage), DEFAULT_PLAYBACK_PREFERENCES);
  store.set(PLAYBACK_PREFERENCES_KEY, JSON.stringify({ rate: 99, follow: 'yes' }));
  assert.deepEqual(loadPlaybackPreferences(mockStorage), DEFAULT_PLAYBACK_PREFERENCES);

  const brokenStorage = {
    getItem: () => { throw new Error('blocked'); },
    setItem: () => { throw new Error('blocked'); },
  };
  assert.deepEqual(loadPlaybackPreferences(brokenStorage), DEFAULT_PLAYBACK_PREFERENCES);
  assert.doesNotThrow(() => savePlaybackPreferences({ rate: 2, follow: true }, brokenStorage));
});

test('transcript search matches case-insensitively, preserves exact text and supports speaker filtering', () => {
  const entries = [
    makeEntry(1, 0, 4, 'API 接口时延评估，确认 API 指标'),
    makeEntry(2, 4, 8, '林老师补充预算与排期'),
    makeEntry(3, 8, 12, '再次核对 api 方案细节'),
    makeEntry(4, 12, 16, '未区分片段提到预算'),
  ];
  const speakers = {
    settings: { revision: 1, participants: ['林老师'], bindings: { 1: '林老师' }, overrides: {} },
    turns: { 1: 1, 2: 2, 3: 1, 4: 0 },
    labels: {
      2: { group: 2, name: '林老师', manual: true, suggestion: '' },
    },
  };

  const segments = splitHighlightSegments(entries[0].text, 'api');
  assert.equal(segments.map(s => s.text).join(''), entries[0].text);
  assert.equal(findKeywordMatches(entries[0].text, 'API').length, 2);

  assert.equal(entrySpeakerIdentity(speakers, 1)?.key, 'name:林老师');
  assert.equal(entrySpeakerIdentity(speakers, 2)?.key, 'name:林老师');
  assert.equal(entrySpeakerIdentity(speakers, 4)?.key, 'unassigned');

  const filters = collectSpeakerFilters(entries, speakers);
  assert.deepEqual(filters, [
    { key: 'name:林老师', label: '林老师', count: 3 },
    { key: 'unassigned', label: '未区分', count: 1 },
  ]);

  // Disambiguate live group 1 vs reviewed group 1 when both appear in one meeting.
  const mixedSpeakers = {
    settings: { revision: 1, participants: [], bindings: {}, overrides: { 1: 1 } },
    turns: { 1: 1, 2: 2 },
    labels: { 2: { group: 1, reviewed: true, name: '', manual: false, suggestion: '' } },
  };
  assert.deepEqual(collectSpeakerFilters(entries.slice(0, 2), mixedSpeakers), [
    { key: 'group:1', label: '发言人 1 · 原分组', count: 1 },
    { key: 'review:1', label: '发言人 1 · 会后分组', count: 1 },
  ]);

  const unicodeText = '前缀 İstanbul 后缀';
  const unicodeSegments = splitHighlightSegments(unicodeText, 'istanbul');
  assert.equal(unicodeSegments.map(s => s.text).join(''), unicodeText);

  const byKeyword = filterTranscriptEntries(entries, speakers, 'api', '');
  assert.deepEqual(byKeyword.entries.map(e => e.id), [1, 3]);
  assert.equal(byKeyword.matches.length, 3);
  assert.equal(byKeyword.entryMatchOffsets.get(1), 0);
  assert.equal(byKeyword.entryMatchOffsets.get(3), 2);

  const bySpeakerAndKeyword = filterTranscriptEntries(entries, speakers, '预算', 'unassigned');
  assert.deepEqual(bySpeakerAndKeyword.entries.map(e => e.id), [4]);

  const empty = filterTranscriptEntries(entries, speakers, '不存在', 'name:林老师');
  assert.equal(empty.entries.length, 0);
  assert.equal(empty.matches.length, 0);

  assert.equal(stepMatchIndex(0, 3, 1), 1);
  assert.equal(stepMatchIndex(2, 3, 1), 0);
  assert.equal(stepMatchIndex(0, 3, -1), 2);
  assert.equal(stepMatchIndex(0, 0, 1), -1);
});

test('Ctrl+F shortcut guard avoids interfering with inputs, modals, drawer and other views', () => {
  const base = {
    view: 'meeting',
    ctrlOrMeta: true,
    altKey: false,
    shiftKey: false,
    key: 'f',
    defaultPrevented: false,
    hasOpenModal: false,
    drawerOpen: false,
    isEditableTarget: false,
    isTranscriptSearchInput: false,
  };
  assert.equal(shouldCaptureSearchShortcut(base), true);
  assert.equal(shouldCaptureSearchShortcut({ ...base, key: 'F' }), true);
  assert.equal(shouldCaptureSearchShortcut({ ...base, isEditableTarget: true, isTranscriptSearchInput: true }), true);
  assert.equal(shouldCaptureSearchShortcut({ ...base, isEditableTarget: true, isTranscriptSearchInput: false }), false);
  assert.equal(shouldCaptureSearchShortcut({ ...base, hasOpenModal: true }), false);
  assert.equal(shouldCaptureSearchShortcut({ ...base, drawerOpen: true }), false);
  assert.equal(shouldCaptureSearchShortcut({ ...base, view: 'chat' }), false);
  assert.equal(shouldCaptureSearchShortcut({ ...base, defaultPrevented: true }), false);
});

test('computeMenuPosition flips upward near bottom edge and clamps within viewport', () => {
  const normal = computeMenuPosition(
    { left: 200, right: 228, top: 100, bottom: 128 },
    { width: 200, height: 160 },
    { width: 1200, height: 800 },
  );
  assert.equal(normal.placement, 'bottom');
  assert.equal(normal.top, 132);
  assert.equal(normal.left, 28);

  const nearBottom = computeMenuPosition(
    { left: 200, right: 228, top: 740, bottom: 768 },
    { width: 200, height: 160 },
    { width: 1200, height: 800 },
  );
  assert.equal(nearBottom.placement, 'top');
  assert.equal(nearBottom.top, 576);
  assert.ok(nearBottom.top + 160 <= 800 - 8);

  const contextMenuRightEdge = computeMenuPosition(
    { left: 1180, right: 1180, top: 750, bottom: 750 },
    { width: 200, height: 160 },
    { width: 1200, height: 800 },
  );
  assert.equal(contextMenuRightEdge.placement, 'top');
  assert.equal(contextMenuRightEdge.left, 992);

  const tinyViewport = computeMenuPosition(
    { left: 100, right: 128, top: 90, bottom: 118 },
    { width: 200, height: 400 },
    { width: 320, height: 220 },
  );
  assert.equal(tinyViewport.top, 8);
  assert.equal(tinyViewport.maxHeight, 204);
});

test('view state isolates chat drafts per meeting while staying compatible with default draft calls', () => {
  const nav = createViewState('chat');
  nav.setQuestion('默认草稿');
  assert.equal(nav.question(), '默认草稿');

  nav.setQuestion('会议 A 问题', 'm-a');
  nav.setQuestion('会议 B 问题', 'm-b');
  assert.equal(nav.question('m-a'), '会议 A 问题');
  assert.equal(nav.question('m-b'), '会议 B 问题');
  assert.equal(nav.question('m-c'), '');

  // Simulates async completion of Meeting A after switching to Meeting B.
  nav.setQuestion(draft => (draft === '会议 A 问题' ? '' : draft), 'm-a');
  assert.equal(nav.question('m-a'), '');
  assert.equal(nav.question('m-b'), '会议 B 问题');

  // Late completion does not clear newer edits in Meeting B.
  nav.setQuestion('会议 B 新编辑', 'm-b');
  nav.setQuestion(draft => (draft === '会议 B 问题' ? '' : draft), 'm-b');
  assert.equal(nav.question('m-b'), '会议 B 新编辑');

  nav.clearQuestion('m-b');
  assert.equal(nav.question('m-b'), '');
});

test('chat usage thresholds classify normal, 80% amber warning and over-budget states', () => {
  assert.equal(usageWarningThreshold, 80);
  const base = {
    meeting_id: 'm1',
    estimated_tokens: 1000,
    reserved_tokens: 1000,
    total_tokens: 7900,
    context_tokens: 10000,
    over_budget: false,
  };
  assert.equal(usagePercent(base), 79);
  assert.equal(usageLevel(base), 'normal');
  assert.ok(usageDescription(base).includes('点击管理聊天压缩和容量'));

  const warning = { ...base, total_tokens: 8000 };
  assert.equal(usageLevel(warning), 'warning');
  assert.ok(usageDescription(warning).includes('接近上下文上限'));

  const over = { ...base, total_tokens: 10500, over_budget: true };
  assert.equal(usageLevel(over), 'over');
  assert.ok(usageDescription(over).includes('已超出上限'));

  assert.ok(chatQuickQuestions.length >= 3);
  assert.ok(chatQuickQuestions.some(q => q.includes('发言人')));
});

test('renaming a speaker updates the filter text without changing the filter key or count', () => {
  const s = {settings: { participants: [], bindings: {}, overrides: {1:3}, display_names:{'group:3':'小李'} },
    turns: {1:1,2:3}, labels:{1:{name:'发言人3',group:1}}};
  assert.deepEqual(collectSpeakerFilters([{id:1},{id:2}],s), [{ key:'group:3',label:'小李',count:2 }]);
});
