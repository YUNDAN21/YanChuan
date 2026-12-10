import type { BackendMethod, BackendParams, BackendResult } from '../protocol/client';
import type { BackendEventName, BackendPayloads } from '../protocol/events';
import type { Configuration, MeetingData } from '../protocol/types';

export type EmitMockEvent = <K extends BackendEventName>(name: K, payload: BackendPayloads[K], meetingId?: string) => void;
type MockHandler<M extends BackendMethod> =
  (params: BackendParams<M>, emit: EmitMockEvent, meetingId?: string) => BackendResult<M> | Promise<BackendResult<M>>;
export type RegisterMock = <M extends BackendMethod>(method: M, handler: MockHandler<M>) => void;
export interface BrowserMockSource {
  meeting: (id?: string) => MeetingData | null;
  configuration: () => Configuration;
  chat: (id: string) => Promise<BackendResult<'chat.list'>>;
  summaryError: string;
  exportError: string;
}
type MockModule = {
  registerMocks: (register: RegisterMock) => void;
  registerBrowserMocks?: (register: RegisterMock, source: BrowserMockSource) => void;
};

const modules = import.meta.glob<MockModule>('../features/*/mock.ts', { eager: true });

export function createMockRegistry(emit: EmitMockEvent = () => {}, source?: BrowserMockSource) {
  const handlers = new Map<BackendMethod, (params: never, emit: EmitMockEvent, meetingId?: string) => unknown>();
  const register: RegisterMock = (method, handler) => {
    if (handlers.has(method)) throw new Error('开发预览重复注册方法：' + method);
    handlers.set(method, handler);
  };
  for (const module of Object.values(modules)) {
    if (source && module.registerBrowserMocks) module.registerBrowserMocks(register, source);
    else module.registerMocks(register);
  }

  return {
    has: (method: BackendMethod) => handlers.has(method),
    async call<M extends BackendMethod>(method: M, params: BackendParams<M>, meetingId?: string): Promise<BackendResult<M>> {
      const handler = handlers.get(method);
      if (!handler) throw new Error('开发预览未实现方法：' + method);
      return await handler(params as never, emit, meetingId) as BackendResult<M>;
    },
  };
}
