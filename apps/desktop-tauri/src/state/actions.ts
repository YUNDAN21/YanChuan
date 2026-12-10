interface ActionState { busy: boolean; notice: string; error: string }
let state: ActionState = { busy: false, notice: '', error: '' };
const listeners = new Set<() => void>();
let pending = 0;
let noticeTimer: ReturnType<typeof setTimeout> | undefined;

function update(patch: Partial<ActionState>) {
  state = { ...state, ...patch };
  listeners.forEach(listener => listener());
}

export const actionState = {
  snapshot: () => state,
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  },
};

export function notify(text: string) {
  clearTimeout(noticeTimer);
  update({ notice: text });
  if (text) noticeTimer = setTimeout(() => update({ notice: '' }), 3000);
}

export function clearActionError() { update({ error: '' }); }
export function showActionError(error: string) { update({ error }); }

export async function run(action: () => unknown | Promise<unknown>) {
  if (++pending === 1) update({ busy: true });
  try {
    await action();
  } catch (error) {
    showActionError(error instanceof Error ? error.message : String(error));
  } finally {
    if (--pending === 0) update({ busy: false });
  }
}
