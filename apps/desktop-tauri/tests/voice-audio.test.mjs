import test from 'node:test';
import assert from 'node:assert/strict';
import { rate, splitAudio, captureMicrophone } from '../src/features/speakers/voiceAudio.ts';

test('direct audio uses distinct balanced windows and keeps the entire tail', () => {
  for (const n of [6 * rate, 10 * rate + 1, 15 * rate, 23 * rate + 530, 30 * rate]) {
    const clips = splitAudio(new Int16Array(n));
    assert.ok(clips.length >= 2);
    let offset = 0;
    for (const c of clips) {
      assert.equal(c.start, offset);
      assert.ok(c.length >= rate * 3 && c.length <= rate * 5);
      offset += c.length;
    }
    assert.equal(offset, n);
  }
  assert.throws(() => splitAudio(new Int16Array(rate * 6 - 1)), /6 秒/);
});

test('closing during microphone authorization releases a late stream without recording', async () => {
  const before = ['window','navigator','document'].map(k => [k,Object.getOwnPropertyDescriptor(globalThis,k)]);
  try {
    let release;
    let stopped = 0;
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: {
      mediaDevices: { getUserMedia: () => new Promise(resolve => {release = resolve;}) }
    }});
    globalThis.window = { MediaRecorder: class {}, clearInterval };
    globalThis.document = { removeEventListener() {} };
    const controller = new AbortController();
    const waiting = captureMicrophone(controller.signal, assert.fail, assert.fail);
    controller.abort();
    release({getTracks: () => [{stop() { stopped++; }}]});
    await assert.rejects(waiting, {name:'AbortError'});
    assert.equal(stopped,1);
  } finally {
    for(const [key,descriptor] of before) {
      if(descriptor) Object.defineProperty(globalThis,key,descriptor);
      else delete globalThis[key];
    }
  }
});
