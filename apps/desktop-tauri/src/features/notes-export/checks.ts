import { createMockRegistry } from '../../dev/mock';

export async function runChecks() {
  const mock = createMockRegistry();
  if (!mock.has('notes.groups') || !Array.isArray(await mock.call('notes.groups', {}))) {
    throw new Error('笔记功能未注册开发预览应答');
  }
  return ['发现功能 mock 并按后台方法名应答'];
}
