import type { CaptionState, MeetingItem, TranslationResult } from '../protocol/types';
export function captionTail(data: Pick<CaptionState, 'captions' | 'translation_units' | 'translations'>, history = false) {
  if (history) return data;
  const units = data.translation_units.slice(-2);
  const needed = new Set(units.map(unit => unit.key));
  const translations: TranslationResult[] = [];
  for (let i = data.translations.length - 1; i >= 0 && needed.size; i--) {
    const result = data.translations[i];
    if (needed.delete(result.key)) translations.push(result);
  }
  return { captions: data.captions.slice(-2), translation_units: units, translations: translations.reverse() };
}

// Every frame is a snapshot of its view. A newer pending frame supersedes an unsent one.
export function latestPublisher<T extends object>(send: (frame: T) => Promise<unknown>, fail: (error: unknown) => void) {
  let pending: T | undefined;
  let busy = false;
  return async (frame: T) => {
    pending = frame;
    if (busy) return;
    busy = true;
    try {
      while (pending) {
        const next = pending;
        pending = undefined;
        try { await send(next); } catch (error) { fail(error); }
      }
    } finally { busy = false; }
  };
}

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
function audioPosition(ms: number) {
  const seconds = Math.floor(ms / 1000);
  const fraction = ms % 1000;
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map(pad).join(':') + (fraction ? '.' + String(fraction).padStart(3, '0').replace(/0+$/, '') : '');
}

export function fileSummary(item: Pick<MeetingItem, 'status' | 'file_progress'>, short = false) {
  const progress = item.file_progress;
  if (!progress) return '';
  const label = item.status === 'ended' ? '转写完成' : item.status === 'stopped' ? '已停止'
    : item.status === 'cancelled' ? '已取消' : item.status === 'error' ? '转写失败' : '转写中断';
  const position = audioPosition(progress.processed_ms);
  if (short) return label + ' · ' + position;
  const total = progress.total_ms == null ? '' : ' / ' + audioPosition(progress.total_ms);
  return label + ' · 已处理 ' + position + total;
}

export function meetingGroups(meetings: MeetingItem[], query: string, directory: string, recording: boolean, now = new Date(), importing = false) {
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
    groups[isToday ? 0 : 1].rows.push({ ...item, current, live, detail: live ? '录制中' : current && importing ? '正在转写文件' : fileSummary(item, true) || date + clock + (span ? ' · ' + span : '') });
  }
  return groups.filter(group => group.rows.length);
}
export function translationIndex(results: TranslationResult[]) {
  const index = new Map<string, TranslationResult>();
  for (const result of results) index.set(result.key, result);
  return index;
}
export function matching(unit: { key: string; text: string; pending: boolean }, settings: { target_language: string }, index: ReadonlyMap<string, TranslationResult>) {
  const result = index.get(unit.key);
  return result && result.source_text === unit.text && result.target_language === settings.target_language &&
    result.pending === unit.pending ? result : undefined;
}
export function translationLabel(result: TranslationResult | undefined, unavailable: boolean) {
  switch (result?.state) {
    case 'ready': return result.text;
    case 'queued': return '等待翻译';
    case 'running': return '翻译中…';
    case 'error': return '翻译失败';
    case 'skipped': return '已跳过';
    default: return unavailable ? '翻译服务不可用' : '未提交翻译';
  }
}
export function compact(model: Pick<CaptionState, 'configuration' | 'translation_units' | 'translations'> & { translation_state?: string }): string[] | null {
  const settings = model.configuration?.captions;
  if (!settings?.enabled || settings.display_mode === 'original') return null;
  const units = model.translation_units ?? [];
  const current = units[units.length - 1];
  if (!current) return [model.translation_state || (settings.display_mode === 'translated' ? '译文将在这里显示' : '字幕和译文将在这里显示')];
  const index = translationIndex(model.translations ?? []);
  const latest = translationLabel(matching(current, settings, index), !index.size && !!model.translation_state);
  if (settings.display_mode !== 'translated') return [current.text, latest];
  const previous = units[units.length - 2];
  const result = previous && matching(previous, settings, index);
  return result?.state === 'ready' ? [result.text, latest] : [latest];
}
