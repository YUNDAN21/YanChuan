import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import {
  checkRelease, currentNotes, day, isNewer, latestApi, parseRelease, projectUrl,
  readPreferences, releaseUrl, savePreferences, untilCheck,
} from '../src/features/settings/updates.ts';

const release = { tag_name: 'v0.10.0', prerelease: false, draft: false };

test('only newer formal releases are offered, including a stable build after its preview', () => {
  assert.equal(isNewer('0.10.0', '0.9.9'), true);
  assert.equal(isNewer('1.0.0', '0.12.40'), true);
  assert.equal(isNewer('0.6.2', '0.6.2-rc.4'), true);
  assert.equal(isNewer('0.6.2', '0.6.2+local'), false);
  assert.equal(isNewer('0.6.2', '0.6.3'), false);
  assert.equal(isNewer('0.6.2', ''), false);
  assert.equal(isNewer('0.6.2', '0.6.2'), false);
});

test('release links always use the known project and a stable tag', async () => {
  const result = await checkRelease(new AbortController().signal, async (url, init) => {
    assert.equal(url, latestApi);
    assert.equal(init.redirect, 'error');
    assert.equal(init.credentials, 'omit');
    assert.equal(init.referrerPolicy, 'no-referrer');
    return Response.json({ ...release, html_url: 'https://example.invalid' });
  });
  assert.equal(releaseUrl(result), projectUrl + '/releases/tag/v0.10.0');
  assert.equal(releaseUrl('../bad'), projectUrl + '/releases');
  for (const input of [null, {}, { ...release, draft: true }, { ...release, prerelease: true },
    ...['v0.7.0-rc', '0.7.0', 'v0.06.2', 'v0.7.0/suffix', 'v0.0.1+build'].map(tag_name => ({ ...release, tag_name }))]) {
    assert.throws(() => parseRelease(input));
  }
  const config = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url)));
  const connect = config.app.security.csp.split(';').map(x => x.trim()).find(x => x.startsWith('connect-src '));
  assert.deepEqual(connect.split(' ').filter(x => x.startsWith('https:')), [latestApi]);
});

test('network failures, invalid responses and throttling never report up to date', async () => {
  const signal = new AbortController().signal;
  await assert.rejects(checkRelease(signal, async () => { throw Error('offline'); }), /无法连接/);
  await assert.rejects(checkRelease(signal, async () => new Response('', { status: 429 })), /限制请求/);
  await assert.rejects(checkRelease(signal, async () => new Response('bad json')), /无法识别/);
  await assert.rejects(checkRelease(AbortSignal.abort(), async () => { throw Error(); }), /超时/);
});

test('daily checks are opt-in, survive a restart and are throttled even after failure', () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  const storage = new Map();
  try {
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value),
    } });
    const first = readPreferences();
    assert.equal(first.automatic, false);
    assert.equal(first.highlights, true);
    assert.equal(untilCheck(first.attempted), 0);
    const now = 123456789;
    const saved = { ...first, automatic: true, installed: '0.6.2', highlights: false,
      attempted: now, checked: now - 100, latest: '0.7.0', dismissed: '0.7.0' };
    assert(savePreferences(saved));
    assert.deepEqual(readPreferences(now), saved);
    assert.equal(untilCheck(now, now + 30), day - 30);
    assert.equal(untilCheck(now, now + day), 0);
    assert.equal(untilCheck(now, now - 1), 0);
    storage.set([...storage.keys()][0], '{bad');
    assert.deepEqual(readPreferences(), first);
  } finally {
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else delete globalThis.localStorage;
  }
});

test('offline documents include the full license and only the installed version notes', () => {
  const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
  assert.match(read('../../../LICENSE'), /END OF TERMS AND CONDITIONS/);
  const versions = '## v1.2.10 — today\r\n\r\n- New\r\n## v1.2.1 — old\r\n- Old';
  assert.equal(currentNotes(versions, '1.2.1'), '- Old');
  assert.equal(currentNotes(versions, '1.2.10'), '- New');
  assert.equal(currentNotes(versions, '1.2.0'), '');
  assert.match(currentNotes(read('../../../CHANGELOG.md'), '0.6.2'), /添加声纹/);
  const version = JSON.parse(read('../package.json')).version;
  assert.ok(currentNotes(read('../../../CHANGELOG.md'), version), 'missing notes for the installed version');
  assert.match(currentNotes(read('../../../CHANGELOG.md'), '0.6.3'), /关于与更新/);
});
