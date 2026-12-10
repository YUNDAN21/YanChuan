import { backend_call, type BackendParams } from '../../protocol/client';
import type { ApiProfile, CaptionSettings, DeviceInfo, ModelDownload, PromptTemplate } from '../../protocol/types';

export const usesLocalAgent = (profile: ApiProfile) => profile.connection === 'codex' || profile.connection === 'agy';

export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function profileError(error: unknown, profiles: readonly ApiProfile[]) {
  let message = errorMessage(error);
  const keys = profiles.flatMap(profile => [profile.api_key, profile.api_key.trim()])
    .filter(Boolean).sort((left, right) => right.length - left.length);
  for (const key of new Set(keys)) message = message.split(key).join('〔已隐藏〕');
  return message;
}

export function availableDevice(devices: DeviceInfo[], kind: DeviceInfo['kind'], id: string | null) {
  return id && devices.some(device => device.kind === kind && device.id === id) ? id : null;
}

export function recordingParams(mode: BackendParams<'recordings.preview'>['mode'], value: string) {
  const count = Number(value);
  if (!Number.isInteger(count) || count < 1 || count > 999) throw new Error('录音保留数量须为 1–999 的整数');
  return { mode, count };
}

export function configureRecording(params: ReturnType<typeof recordingParams>, confirmation: string, call = backend_call) {
  return call('recordings.configure', { ...params, confirmation });
}

export function fetchProfileCatalog(draft: ApiProfile, includeModels: boolean, call = backend_call) {
  if (usesLocalAgent(draft)) return call('profiles.agent_catalog', {
    connection: draft.connection, executable: draft.executable.trim(), include_models: includeModels,
  });
  return call('profiles.models', { base_url: draft.base_url.trim(), protocol: draft.protocol || 'chat_completions' })
    .then(models => ({ executable: '', default_model: '', models: models.map(id => ({ id, label: id })), warning: '' }));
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
