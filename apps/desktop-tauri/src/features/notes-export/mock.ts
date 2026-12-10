import type { RegisterMock } from '../../dev/mock';

export function registerMocks(register: RegisterMock) {
  register('notes.groups', () => []);
  register('notes.list', () => []);
}
