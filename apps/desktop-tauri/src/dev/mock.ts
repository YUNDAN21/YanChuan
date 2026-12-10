import type { BackendMethod, BackendParams, BackendResult } from '../protocol/client';
import type { BackendEventName, BackendPayloads } from '../protocol/events';

export type EmitMockEvent = <K extends BackendEventName>(name: K, payload: BackendPayloads[K]) => void;
type MockHandler<M extends BackendMethod> =
  (params: BackendParams<M>, emit: EmitMockEvent) => BackendResult<M> | Promise<BackendResult<M>>;
export type RegisterMock = <M extends BackendMethod>(method: M, handler: MockHandler<M>) => void;
type MockModule = { registerMocks: (register: RegisterMock) => void };

const modules = import.meta.glob<MockModule>('../features/*/mock.ts', { eager: true });

export function createMockRegistry(emit: EmitMockEvent = () => {}) {
  const handlers = new Map<BackendMethod, (params: never, emit: EmitMockEvent) => unknown>();
  const register: RegisterMock = (method, handler) => {
    if (handlers.has(method)) throw new Error('开发预览重复注册方法：' + method);
    handlers.set(method, handler);
  };
  for (const module of Object.values(modules)) module.registerMocks(register);

  return {
    has: (method: BackendMethod) => handlers.has(method),
    async call<M extends BackendMethod>(method: M, params: BackendParams<M>): Promise<BackendResult<M>> {
      const handler = handlers.get(method);
      if (!handler) throw new Error('开发预览未实现方法：' + method);
      return await handler(params as never, emit) as BackendResult<M>;
    },
  };
}
