import { invoke as nativeInvoke } from '@tauri-apps/api/core';
import { listen as nativeListen, type UnlistenFn } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';

export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
// Vite removes this branch and its dynamic import from production builds.
const mock = import.meta.env.DEV && typeof window !== 'undefined' && !isTauri ? import('./dev/browserMock') : null;
export async function invoke<T = unknown>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  return mock ? (await mock).invoke<T>(command, args) : nativeInvoke<T>(command, args);
}
export async function listen<T>(name: string, handler: (value: T) => void): Promise<UnlistenFn> {
  return mock ? (await mock).listen(name, handler) : nativeListen<T>(name, event => handler(event.payload));
}
export function windowLabel() {
  return isTauri ? getCurrentWindow().label : import.meta.env.DEV && new URLSearchParams(location.search).has('captions') ? 'captions' : 'main';
}
export async function dragWindow() { if (isTauri) await getCurrentWindow().startDragging(); }
export const afterPaint = () => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
export async function resizeWindow(direction: 'North' | 'NorthEast' | 'East' | 'SouthEast' | 'South' | 'SouthWest' | 'West' | 'NorthWest') {
  if (isTauri) await getCurrentWindow().startResizeDragging(direction);
}
export async function windowAction(action: 'minimize' | 'toggleMaximize' | 'close') {
  if (isTauri) await getCurrentWindow()[action]();
}
