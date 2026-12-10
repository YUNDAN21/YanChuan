import { backend_call, type BackendParams } from '../../protocol/client';
import type { ApiProfile, CaptionSettings, ModelDownload, PromptTemplate } from '../../protocol/types';

export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function recordingParams(mode: BackendParams<'recordings.preview'>['mode'], value: string) {
  const count = Number(value);
  if (!Number.isInteger(count) || count < 1 || count > 999) throw new Error('录音保留数量须为 1–999 的整数');
  return { mode, count };
}

export function configureRecording(params: ReturnType<typeof recordingParams>, confirmation: string, call = backend_call) {
  return call('recordings.configure', { ...params, confirmation });
}

export function defaultTemplateBody(defaults: PromptTemplate[], id?: string) {
  return (defaults.find(template => template.id === id) ?? defaults[0])?.prompt ?? '';
}

export function captionDraft(settings: CaptionSettings, profiles: readonly Pick<ApiProfile, 'id' | 'name'>[]): CaptionSettings {
  return {
    enabled: settings.enabled, display_mode: settings.display_mode, target_language: settings.target_language,
    api_profile_id: profiles.some(profile => profile.id === settings.api_profile_id) ? settings.api_profile_id : null,
  };
}

export function downloadProgress(download: ModelDownload) {
  const total = download.total ?? 0;
  if (download.state === 'downloading' && total <= 0) return undefined;
  if (total > 0) return Math.min(100, Math.max(0, 100 * (download.current ?? 0) / total));
  return download.state === 'completed' ? 100 : 0;
}
