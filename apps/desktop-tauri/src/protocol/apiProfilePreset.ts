import type { ApiProfile } from './types';

export interface ApiProfilePreset { name: string; base_url?: string; protocol?: string; connection?: string }

export const providers: readonly ApiProfilePreset[] = [
  { name: 'DeepSeek', base_url: 'https://api.deepseek.com/v1' },
  { name: '硅基流动', base_url: 'https://api.siliconflow.cn/v1' },
  { name: 'OpenAI', base_url: 'https://api.openai.com/v1', protocol: 'responses' },
  { name: 'Anthropic', base_url: 'https://api.anthropic.com/v1', protocol: 'anthropic' },
  { name: 'OpenRouter', base_url: 'https://openrouter.ai/api/v1' },
];
export const protocols: readonly ApiProfilePreset[] = [
  { name: 'Chat Completions', protocol: 'chat_completions' },
  { name: 'Responses', protocol: 'responses' },
  { name: 'Anthropic Messages', protocol: 'anthropic' },
];
export const agents: readonly ApiProfilePreset[] = [
  { name: 'Codex', connection: 'codex' },
  { name: 'Antigravity (agy)', connection: 'agy' },
];

export function profileTypeLabel(profile: ApiProfile) {
  if (profile.connection === 'codex' || profile.connection === 'agy') {
    return agents.find(agent => agent.connection === profile.connection)?.name ?? profile.connection;
  }
  return protocols.find(protocol => protocol.protocol === profile.protocol)?.name ?? profile.protocol;
}

export function createProfileDraft(preset: ApiProfilePreset): ApiProfile {
  return {
    id: crypto.randomUUID().replace(/-/g, ''), name: preset.name, base_url: preset.base_url ?? '',
    protocol: preset.protocol ?? 'chat_completions', connection: preset.connection ?? 'http',
    model: '', api_key: '', executable: '',
  };
}
