const assert = require('node:assert/strict');
const test = require('node:test');
const score = require('./score.cjs');

test('independent overlapping turns are not merged', () => {
  const truth=[{start:0,end:2,voice:0},{start:1,end:3,voice:1}];
  const rows=truth.map(t=>({...t,speaker:t.voice+1}));
  for(const order of [rows,rows.slice().reverse()]) {
    const result=score(truth,order);
    assert.equal(result.hits,2);
    assert.equal(result.merged,0);
    assert.equal(result.der,0);
  }
  assert.equal(score(truth,[rows[0]]).merged,2);
});

test('a cut in a long gap or at the next onset is a valid boundary', () => {
  for (const next of [6.5, 3.5]) {
    const truth = [{start:0, end:5, voice:0}, {start:next, end:10, voice:1}];
    const rows = truth.map(t => ({...t, speaker:t.voice+1}));
    for (const start of next > 5 ? [5, 5.75, next] : [next]) {
      const result = score(truth, [rows[0], {...rows[1], start}]);
      assert.equal(result.boundaries, 1);
      assert.equal(result.fp, 0);
    }
  }
});

test('a merged segment barely touching another turn still misses it', () => {
  const truth = [0, 2, 4].map((start, voice) => ({start, end:start+2, voice}));
  const result = score(truth, [{start:0, end:4.02, speaker:1}]);
  assert.equal(result.merged, 2);
  assert.equal(result.missed, 1);
});

test('coincident turns share a prediction only when the second row is missing', () => {
  const truth = [0, 1].map(voice => ({start:0, end:2, voice}));
  const rows = truth.map(t => ({...t, speaker:t.voice+1}));
  for (const order of [rows, rows.slice().reverse()]) {
    const {hits, merged, extras, der} = score(truth, order);
    assert.deepEqual([hits, merged, extras, der], [2, 0, 0, 0]);
  }
  assert.equal(score(truth, rows.slice(0, 1)).merged, 2);
});
