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
