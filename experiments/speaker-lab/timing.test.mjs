import assert from 'node:assert/strict';
import test from 'node:test';
import {differences} from './timing.mjs';

const A = {rows:[{start:0,end:2,speaker:1}]};
const empty = {rows:[]};

test('unrun tracks do not contribute differences', () => {
  assert.deepEqual(differences({A}), []);
  assert.deepEqual(differences({A,C:null}), []);
});

test('a completed empty track differs from the full segment in either order', () => {
  assert.deepEqual(differences({A,C:empty}), [0]);
  assert.deepEqual(differences({A:empty,C:A}), [0]);
  assert.deepEqual(differences({A:empty,C:empty}), []);
});

test('a partial gap navigates to its start even with different speaker numbers', () => {
  assert.deepEqual(differences({A,C:{rows:[{start:0,end:1,speaker:3}]}}), [1]);
});
