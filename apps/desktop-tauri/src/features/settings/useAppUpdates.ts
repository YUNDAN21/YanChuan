import { useCallback, useEffect, useRef, useState } from 'react';
import { checkRelease, isNewer, readPreferences, savePreferences, untilCheck, type UpdatePreferences } from './updates';

export function useAppUpdates(version: string, enabled: boolean) {
  const [prefs, setPrefs] = useState(() => readPreferences());
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState('');
  const [storageError, setStorageError] = useState(false);
  const [showHighlights, setShowHighlights] = useState(() =>
    enabled && prefs.highlights && isNewer(version, prefs.installed));
  const state = useRef(prefs);
  const pending = useRef<AbortController | null>(null);

  const change = useCallback((patch: Partial<UpdatePreferences>) => {
    const next = { ...state.current, ...patch };
    state.current = next;
    setPrefs(next);
    setStorageError(!savePreferences(next));
  }, []);

  useEffect(() => {
    if (enabled && version && state.current.installed !== version) change({ installed: version });
    return () => { pending.current?.abort(); pending.current = null; };
  }, [enabled, version, change]);

  const check = useCallback(async () => {
    if (pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setChecking(true);
    setError('');
    change({ attempted: Date.now() });
    const timeout = window.setTimeout(() => controller.abort(), 12000);
    try {
      const latest = await checkRelease(controller.signal);
      if (pending.current === controller) change({ latest, checked: Date.now() });
    } catch (reason) {
      if (pending.current === controller) setError(reason instanceof Error ? reason.message : '检查失败，请稍后重试。');
    } finally {
      clearTimeout(timeout);
      if (pending.current === controller) {
        pending.current = null;
        setChecking(false);
      }
    }
  }, [change]);

  useEffect(() => {
    if (!enabled || !prefs.automatic || checking) return;
    let timer: number;
    function schedule() {
      clearTimeout(timer);
      const delay = untilCheck(state.current.attempted);
      if (delay) timer = window.setTimeout(schedule, delay);
      else if (state.current.automatic) void check();
    }
    schedule();
    window.addEventListener('focus', schedule);
    return () => { clearTimeout(timer); window.removeEventListener('focus', schedule); };
  }, [prefs.automatic, prefs.attempted, enabled, checking, check]);

  const available = isNewer(prefs.latest, version) ? prefs.latest : '';
  return {
    prefs, checking, error, check, storageError, available,
    showHighlights, closeHighlights: () => setShowHighlights(false),
    announce: enabled && prefs.automatic && available && prefs.dismissed !== available ? available : '',
    dismiss: () => change({ dismissed: available }),
    setAutomatic: (automatic: boolean) => change({ automatic, dismissed: '' }),
    setHighlights: (highlights: boolean) => change({ highlights }),
  };
}
export type AppUpdates = ReturnType<typeof useAppUpdates>;
