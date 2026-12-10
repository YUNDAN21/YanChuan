import type { CaptionState, MeetingItem, TranslationResult } from '../protocol/types';
export function captionWindowExpanded(expanded: boolean, translationSettingsOpen: boolean) {
  return expanded || translationSettingsOpen;
}
const offset = 8 * 3600000;
export function displayDate(value: string) { return new Date(new Date(value).getTime() + offset); }
const pad = (n: number) => String(n).padStart(2, '0');
export function duration(start?: string | null, end?: string | null) {
  if (!start || !end) return '';
  const delta = new Date(end).getTime() - new Date(start).getTime();
  if (!Number.isFinite(delta) || delta < 0) return '';
  const minutes = Math.round(delta / 60000);
  return minutes < 1 ? '不到 1 分钟' : minutes < 60 ? minutes + ' 分钟' : Math.floor(minutes / 60) + ' 小时' + (minutes % 60 ? ' ' + minutes % 60 + ' 分钟' : '');
}
export function meetingGroups(meetings: MeetingItem[], query: string, directory: string, recording: boolean, now = new Date()) {
  const today = displayDate(now.toISOString()).toISOString().slice(0, 10);
  const groups: { key: string; rows: (MeetingItem & { current: boolean; live: boolean; detail: string })[] }[] = [{ key: '今天', rows: [] }, { key: '更早', rows: [] }];
  for (const item of meetings.filter(item => item.title.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()))) {
    const started = displayDate(item.started_at);
    const valid = Number.isFinite(started.getTime());
    const current = item.directory.toLowerCase() === directory.toLowerCase();
    const live = current && recording;
    const isToday = valid && started.toISOString().slice(0, 10) === today;
    const clock = valid ? pad(started.getUTCHours()) + ':' + pad(started.getUTCMinutes()) : item.started_at;
    const date = valid && !isToday ? pad(started.getUTCMonth() + 1) + '-' + pad(started.getUTCDate()) + ' ' : '';
    const span = duration(item.started_at, item.ended_at);
    groups[isToday ? 0 : 1].rows.push({ ...item, current, live, detail: live ? '录制中' : date + clock + (span ? ' · ' + span : '') });
  }
  return groups.filter(group => group.rows.length);
}
export function matching(unit: { key: string; text: string }, settings: { target_language: string }, results: TranslationResult[]) {
  return results.find(result => result.key === unit.key && result.source_text === unit.text && result.target_language === settings.target_language);
}
export function compact(model: Pick<CaptionState, 'configuration' | 'translation_units' | 'translations'>): string[] | null {
  const settings = model.configuration?.captions;
  if (!settings?.enabled || settings.display_mode === 'original') return null;
  const units = model.translation_units ?? [];
  const result = (unit: { key: string; text: string }) => matching(unit, settings, model.translations ?? []);
  if (settings.display_mode === 'translated') {
    const ready = units.filter(unit => result(unit)?.state === 'ready').slice(-2);
    return ready.length ? ready.map(unit => result(unit)!.text) : [units.length ? '翻译中…' : '译文将在这里显示'];
  }
  const current = units[units.length - 1];
  return current ? [current.text, result(current)?.state === 'ready' ? result(current)!.text : '翻译中…'] : ['字幕和译文将在这里显示'];
}
