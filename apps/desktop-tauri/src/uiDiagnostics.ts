import { ui_diagnostic } from './protocol/client';

function exceptionType(error: unknown) {
  for (const type of [TypeError, RangeError, ReferenceError, SyntaxError, URIError, EvalError, DOMException, Error]) {
    if (error instanceof type) return type.name;
  }
  return 'UnknownError';
}

export function diagnosticFields(error: unknown, origin: string) {
  const kind = exceptionType(error);
  const frames: string[] = [];
  if (!(error instanceof Error || error instanceof DOMException)) return { kind, stack: '' };
  const header = Error.prototype.toString.call(error) + '\n';
  const stack = error.stack;
  if (typeof stack !== 'string' || !stack.startsWith(header)) return { kind, stack: '' };
  for (const line of stack.slice(header.length).split('\n')) {
    const match = /^\s+at (?:[^()\r\n]* \()?((?:https?|tauri):\/\/[^\s()]+):(\d+):(\d+)\)?\s*$/.exec(line);
    if (!match || !match[1].startsWith(origin + '/')) continue;
    const path = match[1].slice(origin.length);
    if (/^\/(?:assets|src)\/[a-zA-Z0-9_/-]+\.(?:js|tsx?)$/.test(path)) {
      frames.push(`${path}:${match[2]}:${match[3]}`);
      if (frames.length === 32) break;
    }
  }
  return { kind, stack: frames.join('\n') };
}

export function listenForUiErrors() {
  function record(error: unknown) {
    try { void ui_diagnostic(diagnosticFields(error, location.origin)).catch(() => {}); }
    catch { /* An invalid exception object must not cause another uncaught error. */ }
  }
  window.addEventListener('error', event => { if (event instanceof ErrorEvent) record(event.error); });
  window.addEventListener('unhandledrejection', event => record(event.reason));
}
