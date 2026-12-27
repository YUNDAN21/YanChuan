// Main WebView only. Hiding to the tray never enters this path.
let editor: (() => Promise<void>) | undefined;
let pending: Promise<void> | undefined;

export function registerExitSave(save: () => Promise<void>) {
  editor = save;
  return () => { if (editor === save) editor = undefined; };
}

export function prepareExit(finish: () => Promise<unknown>): Promise<void> {
  return pending ??= (async () => {
    await editor?.();
    await finish();
  })().finally(() => { pending = undefined; });
}

// Never stop a task just because the user requested a window close.
interface Activity { connected?: boolean; active: boolean; session_id: string | null; state: string }
export async function stopForExit(
  expected: string | null, read: () => Activity, subscribe: (check: () => void) => () => void,
  stop: (id: string) => Promise<unknown>, timeout = 120000,
) {
  const current = read();
  if (current.connected === false) throw new Error('与服务的连接已断开，请重新连接后确认任务状态。');
  if (!current.active) return;
  if (!expected || expected !== current.session_id) throw new Error('当前任务已变化，请重新确认退出。');
  if (current.state !== 'draining') await stop(expected);
  await new Promise<void>((resolve, reject) => {
    function finish(message?: string) {
      clearTimeout(timer);
      unsubscribe();
      if (message) reject(new Error(message)); else resolve();
    }
    function check() {
      const now = read();
      if (now.connected === false) finish('与服务的连接已断开，请确认保存结果。');
      else if (!now.active) finish(now.state === 'error' ? '任务未正常结束，请检查保存结果。' : undefined);
      else if (now.session_id !== expected) finish('当前任务已变化，请重新确认退出。');
    }
    const timer = setTimeout(() => finish('仍在等待任务结束，请核对保存结果后再退出。'), timeout);
    const unsubscribe = subscribe(check);
    check();
  });
}
