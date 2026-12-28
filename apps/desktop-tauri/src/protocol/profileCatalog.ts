import { backend_call } from './client';
import type { ApiProfile } from './types';

export const usesLocalAgent = (profile?: ApiProfile) => profile?.connection === 'codex' || profile?.connection === 'agy';

export function profileError(error: unknown, profiles: readonly ApiProfile[]) {
  let message = error instanceof Error ? error.message : String(error);
  const keys = profiles.flatMap(({ api_key }) => [api_key, api_key?.trim()]).filter((key): key is string => !!key);
  const variants = keys.flatMap(key => [key, new URLSearchParams({ key }).toString().slice(4)]);
  for (const key of new Set(variants.sort((left, right) => right.length - left.length))) {
    message = message.split(key).join('〔已隐藏〕');
  }
  return message;
}

export async function fetchProfileCatalog(profile: ApiProfile, includeModels: boolean, call = backend_call) {
  if (usesLocalAgent(profile)) return call('profiles.agent_catalog', {
    connection: profile.connection, executable: profile.executable?.trim() ?? '', include_models: includeModels,
  });
  const models = await call('profiles.models', {
    base_url: profile.base_url?.trim() ?? '', api_key: profile.api_key?.trim() ?? '', protocol: profile.protocol || 'chat_completions',
  });
  return { executable: '', default_model: '', models: models.map(id => ({ id, label: id })), warning: '' };
}
