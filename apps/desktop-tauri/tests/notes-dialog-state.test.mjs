import assert from 'node:assert/strict';
import test from 'node:test';
import {
  deleteGroupWarning,
  deleteNoteWarning,
  isNoteDirty,
  isSaveShortcut,
} from '../src/features/notes-export/noteDialogState.ts';

test('dirty detection tracks both note edits and group rename independently', () => {
  const note = { title: '周会纪要', content: '第一版' };
  const group = { title: '产品例会' };
  assert.equal(isNoteDirty(note, group, { title: '周会纪要', content: '第一版' }, '产品例会'), false);
  assert.equal(isNoteDirty(note, group, { title: '周会纪要', content: '第二版' }, '产品例会'), true);
  assert.equal(isNoteDirty(note, group, { title: '新标题', content: '第一版' }, '产品例会'), true);
  assert.equal(isNoteDirty(note, group, { title: '周会纪要', content: '第一版' }, '研发例会'), true);
  assert.equal(isNoteDirty(null, group, { title: '', content: '' }, '研发例会'), true);
  assert.equal(isNoteDirty(null, null, { title: '', content: '' }, ''), false);
});

test('Ctrl+S and Cmd+S trigger note saving without colliding with Alt combos', () => {
  assert.equal(isSaveShortcut({ key: 's', ctrlKey: true, metaKey: false, altKey: false }), true);
  assert.equal(isSaveShortcut({ key: 'S', ctrlKey: true, metaKey: false, altKey: false }), true);
  assert.equal(isSaveShortcut({ key: 's', ctrlKey: false, metaKey: true, altKey: false }), true);
  assert.equal(isSaveShortcut({ key: 's', ctrlKey: true, metaKey: false, altKey: true }), false);
  assert.equal(isSaveShortcut({ key: 's', ctrlKey: false, metaKey: false, altKey: false }), false);
  assert.equal(isSaveShortcut({ key: 'a', ctrlKey: true, metaKey: false, altKey: false }), false);
});

test('delete warnings clearly distinguish groups from notes', () => {
  assert.match(deleteGroupWarning('架构评审'), /删除分组「架构评审」/);
  assert.match(deleteGroupWarning('   '), /删除当前分组/);
  assert.match(deleteNoteWarning('接口清单'), /删除笔记「接口清单」/);
  assert.match(deleteNoteWarning(undefined), /删除当前笔记/);
});
