import type { AudioSource, Language } from '../protocol/types';

type Preferences = { source: AudioSource; language: Language; identify: boolean;
  microphone_id: string | null; system_id: string | null };
const key = 'yanchuan.recording.preferences';

export function readRecordingPreferences(): Preferences {
  let saved: Partial<Preferences> = {};
  try { saved = JSON.parse(localStorage.getItem(key) ?? '{}') ?? {}; } catch { /* optional storage */ }
  return {
    source: saved.source === 'system' || saved.source === 'microphone' ? saved.source : 'both',
    language: saved.language === 'en' || saved.language === 'ja' || saved.language === 'zh' ? saved.language : 'auto',
    identify: saved.identify !== false,
    microphone_id: typeof saved.microphone_id === 'string' ? saved.microphone_id : null,
    system_id: typeof saved.system_id === 'string' ? saved.system_id : null,
  };
}

export function saveRecordingPreferences(patch: Partial<Preferences>) {
  try { localStorage.setItem(key, JSON.stringify({ ...readRecordingPreferences(), ...patch })); }
  catch { /* keep the current in-memory selection */ }
}
