import assert from 'node:assert/strict';
import test from 'node:test';
import {
  nextTabIndex,
  selectInitialModalFocusIndex,
  shouldCloseOnBackdrop,
  shouldCloseOnEscape,
} from '../src/ui/modalFocus.ts';

test('explicit focus target overrides close button and tab avoidance', () => {
  const index = selectInitialModalFocusIndex([
    { explicit: false, inBody: true, isClose: false, isActiveTab: true, isTab: true },
    { explicit: true, inBody: false, isClose: true, isActiveTab: false, isTab: false },
    { explicit: false, inBody: true, isClose: false, isActiveTab: false, isTab: false },
  ]);
  assert.equal(index, 1);
});

test('default focus skips close buttons, active tabs, and tab strips in favor of body controls', () => {
  const index = selectInitialModalFocusIndex([
    { explicit: false, inBody: true, isClose: false, isActiveTab: true, isTab: true },
    { explicit: false, inBody: true, isClose: false, isActiveTab: false, isTab: true },
    { explicit: false, inBody: true, isClose: false, isActiveTab: false, isTab: false },
    { explicit: false, inBody: false, isClose: true, isActiveTab: false, isTab: false },
  ]);
  assert.equal(index, 2);
});

test('falls back to dialog panel when only tabs and close buttons are available', () => {
  const index = selectInitialModalFocusIndex([
    { explicit: false, inBody: true, isClose: false, isActiveTab: true, isTab: true },
    { explicit: false, inBody: true, isClose: false, isActiveTab: false, isTab: true },
    { explicit: false, inBody: false, isClose: true, isActiveTab: false, isTab: false },
    { explicit: false, inBody: false, isClose: true, isActiveTab: false, isTab: false },
  ]);
  assert.equal(index, -1);
});

test('falls back to non-close footer action when body has no controls', () => {
  const index = selectInitialModalFocusIndex([
    { explicit: false, inBody: false, isClose: false, isActiveTab: false, isTab: false },
    { explicit: false, inBody: false, isClose: true, isActiveTab: false, isTab: false },
  ]);
  assert.equal(index, 0);
});

test('backdrop close requires explicit safe flag, non-busy state, and matching pointer down/up', () => {
  assert.equal(shouldCloseOnBackdrop({ backdropClose: true, busy: false, downOnBackdrop: true, upOnBackdrop: true }), true);
  assert.equal(shouldCloseOnBackdrop({ backdropClose: false, busy: false, downOnBackdrop: true, upOnBackdrop: true }), false);
  assert.equal(shouldCloseOnBackdrop({ backdropClose: true, busy: true, downOnBackdrop: true, upOnBackdrop: true }), false);
  assert.equal(shouldCloseOnBackdrop({ backdropClose: true, busy: false, downOnBackdrop: false, upOnBackdrop: true }), false);
  assert.equal(shouldCloseOnBackdrop({ backdropClose: true, busy: false, downOnBackdrop: true, upOnBackdrop: false }), false);
});

test('escape close is blocked while busy, non-topmost, or already handled', () => {
  assert.equal(shouldCloseOnEscape({ busy: false, isTopmost: true, defaultPrevented: false }), true);
  assert.equal(shouldCloseOnEscape({ busy: true, isTopmost: true, defaultPrevented: false }), false);
  assert.equal(shouldCloseOnEscape({ busy: false, isTopmost: false, defaultPrevented: false }), false);
  assert.equal(shouldCloseOnEscape({ busy: false, isTopmost: true, defaultPrevented: true }), false);
});

test('tab trap wraps correctly from edges and panel focus', () => {
  assert.equal(nextTabIndex(-1, 3, false), 0);
  assert.equal(nextTabIndex(-1, 3, true), 2);
  assert.equal(nextTabIndex(2, 3, false), 0);
  assert.equal(nextTabIndex(0, 3, true), 2);
  assert.equal(nextTabIndex(1, 3, false), -1);
  assert.equal(nextTabIndex(0, 0, false), -1);
});
