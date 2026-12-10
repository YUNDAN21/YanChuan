import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createMockRegistry } from '../../dev/mock';
import { initial } from '../../model';
import { createProfileDraft, agents, providers } from '../../protocol/apiProfilePreset';
import type { backend_call } from '../../protocol/client';
import type { BackendPayloads } from '../../protocol/events';
import type { ApiProfile, Configuration, ModelDownload } from '../../protocol/types';
import { CaptionTranslationSettings, ProfilesView, SettingsView } from './index';
import { captionDraft, availableDevice, configureRecording, defaultTemplateBody, downloadProgress, fetchProfileCatalog, profileError, recordingParams } from './settingsOperations';

function check(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function expectError(action: () => unknown, message: string) {
  try { await action(); } catch (error) {
    check(error instanceof Error && error.message.includes(message), '未返回预期的设置错误');
    return;
  }
  throw new Error('设置请求应被拒绝');
}

export async function runChecks() {
  let config = structuredClone(initial.configuration);
  const downloads: ModelDownload[] = [];
  const configured: string[] = [];
  let complete: () => void = () => {};
  const mocks = createMockRegistry((name, data) => {
    if (name === 'configuration') config = data as Configuration;
    if (name === 'models.configured') configured.push((data as BackendPayloads['models.configured']).device);
    if (name === 'models.download') {
      const download = data as ModelDownload;
      downloads.push(download);
      if (download.state === 'completed') complete();
    }
  });
  const call: typeof backend_call = (method, ...[params]) => mocks.call(method, (params ?? {}) as never);
  const noOp = () => {};
  const configuration = structuredClone(initial.configuration);

  const settings = renderToStaticMarkup(createElement(SettingsView, {
    configuration, active: false, connected: false, busy: false, version: '0.1.0', devices: [],
    selectedDevices: { microphone_id: null, system_id: null }, onSelectDevice: noOp, onRefreshDevices: noOp,
    onReconnect: noOp, onManageProfiles: noOp,
  }));
  const categories = ['外观与窗口', '音频设备', '识别模型', 'AI 连接', '提示词模板', '诊断'];
  check(categories.every((category, index) => settings.indexOf(category) > (index > 0 ? settings.indexOf(categories[index - 1]) : -1)),
    '设置分类缺失或顺序错误');
  check(/aria-label="深色主题"[^>]*disabled/.test(settings) && /role="switch"[^>]*disabled/.test(settings), '断线时主题或托盘控件仍可写');
  await mocks.call('window.configure', { close_to_tray: true });
  await mocks.call('appearance.set', { mode: 'dark' });
  check(config.close_to_tray && config.appearance === 'dark', '切换主题丢失托盘设置');
  const devices = await mocks.call('devices.list', {});
  const microphone = devices.find(device => device.kind === 'microphone')!;
  check(availableDevice(devices, 'microphone', microphone.id) === microphone.id &&
    availableDevice([], 'microphone', microphone.id) === null &&
    availableDevice(devices, 'system', microphone.id) === null, '设备消失或种类不符时应改用默认设备');

  const retain = recordingParams('recent', '1');
  for (const invalid of ['', '0', '1000', '1.5']) {
    await expectError(() => recordingParams('recent', invalid), '1–999');
  }
  const preview = await mocks.call('recordings.preview', retain);
  check(preview.deletion_count > 0 && preview.total_bytes > 0, '录音预览未提供待删除范围');
  const afterCancel = await mocks.call('recordings.preview', retain);
  check(afterCancel.token === preview.token && config.recording_retention === 'none', '仅预览时改变了录音或保留设置');
  await expectError(() => configureRecording(retain, 'expired', call), '重新预览');
  const retained = await configureRecording(retain, preview.token, call);
  check(retained.recording_retention === 'recent' && retained.close_to_tray, '确认录音设置未保留其他配置');
  check((await mocks.call('recordings.preview', retain)).deletion_count === 0, '确认后未落实预览范围');
  const keepAll = recordingParams('all', '999');
  const noDeletion = await mocks.call('recordings.preview', keepAll);
  check(noDeletion.deletion_count === 0, '全部保留不应删除录音');
  await configureRecording(keepAll, noDeletion.token, call);

  const draft = createProfileDraft(providers[0]);
  const synthetic = 'fixture-' + draft.id;
  draft.api_key = synthetic;
  const local = createProfileDraft(agents[0]);
  const markup = renderToStaticMarkup(createElement(ProfilesView, {
    configuration: { ...configuration, api_profiles: [draft], selected_api_profile: draft.id }, connected: false, onBack: noOp,
  }));
  check(/<input[^>]*type="password"[^>]*>/.test(markup), '密钥未使用密码输入框');
  check(markup.replace(/<input[^>]*type="password"[^>]*>/, '').includes(synthetic) === false, '密钥出现在密码输入框之外');
  check(/<button[^>]*disabled[^>]*>保存并使用<\/button>/.test(markup) &&
    /aria-label="删除连接"[^>]*disabled|disabled[^>]*aria-label="删除连接"/.test(markup), '断线保存或最后一个连接的删除未禁用');
  const presetMarkup = renderToStaticMarkup(createElement(ProfilesView, { configuration, connected: true, onBack: noOp }));
  check(['服务商预设', '通用 API', '本地 Agent', ...providers.map(provider => provider.name)].every(text => presetMarkup.includes(text)),
    '空配置未显示全部连接预设');
  const candidate = await fetchProfileCatalog(draft, true, (method, ...params) => {
    check(method === 'profiles.models' && !Object.prototype.hasOwnProperty.call(params[0], 'api_key'), '模型查询携带了密钥');
    return call(method, ...params);
  });
  check(candidate.models.length > 0, 'HTTP 模型查询未返回候选');
  const metadata = await fetchProfileCatalog(local, false, call);
  check(metadata.default_model && metadata.executable && !metadata.models.length, '本地 Agent 元数据查询未区分只读配置与模型列表');
  check((await fetchProfileCatalog(local, true, call)).models.length > 0, '本地 Agent 无模型候选');
  await mocks.call('profiles.save', { profiles: [draft, local], selected_id: local.id });
  await expectError(() => mocks.call('profiles.save', { profiles: [{ ...draft, name: '' }], selected_id: draft.id }), 'API 配置名称不能为空');
  check(config.selected_api_profile === local.id && config.api_profiles.length === 2, '保存失败污染了已保存连接');
  const edited: ApiProfile = { ...draft, name: '改名后的连接' };
  await mocks.call('profiles.save', { profiles: [edited], selected_id: edited.id });
  check(config.selected_api_profile === edited.id && config.api_profiles[0].api_key === synthetic && !config.api_profiles.some(profile => profile.id === local.id),
    '编辑或删除连接时覆盖了密码，或没有保存列表');
  check(!profileError(new Error('保存失败：' + synthetic), [edited]).includes(synthetic), '保存错误包含草稿密钥');

  const inventory = await mocks.call('models.list', {});
  await mocks.call('models.configure', { ...inventory.settings, device: 'cpu', directory: inventory.directory });
  check(configured.join() === 'cpu', '未发出模型配置事件');
  const began = await mocks.call('models.download', {});
  check(downloadProgress(began) === undefined, '未知下载总量应显示不定进度');
  await expectError(() => mocks.call('models.configure', inventory.settings), '模型下载中');
  await mocks.call('models.cancel', {});
  check(downloads[downloads.length - 1]?.state === 'cancelled', '取消事件未更新下载状态');
  const finished = new Promise<void>(resolve => { complete = resolve; });
  await mocks.call('models.download', {});
  await finished;
  check(downloads.some(progress => downloadProgress(progress) === 25) && downloadProgress(downloads[downloads.length - 1]) === 100,
    '进度事件未包含分段进度和完成状态');
  check((await mocks.call('models.list', {})).assets.every(asset => asset.ready), '完成后未刷新模型就绪状态');

  const defaults = await mocks.call('templates.defaults', {});
  check(defaults.length === 4 && defaultTemplateBody(defaults, defaults[1].id) === defaults[1].prompt &&
    defaultTemplateBody(defaults, 'custom') === defaults[0].prompt, '恢复正文未按模板 ID 或第一项默认值选取');
  await mocks.call('templates.save', { templates: defaults, selected_id: defaults[1].id });
  check(config.selected_prompt_template === defaults[1].id, '模板未保存');
  await expectError(() => mocks.call('templates.save', {
    templates: [{ ...defaults[1], prompt: '' }], selected_id: defaults[1].id,
  }), '总结提示词不能为空');

  const captions = captionDraft({ ...configuration.captions, api_profile_id: 'removed', ...{ api_key: synthetic } }, [edited]);
  check(captions.api_profile_id === null && !('api_key' in captions), '字幕保存参数未过滤敏感字段或已删除连接');
  await mocks.call('captions.configure', { ...captions, enabled: false, display_mode: 'translated', target_language: 'ja', api_profile_id: edited.id });
  check(config.captions.display_mode === 'translated' && config.captions.target_language === 'ja' &&
    config.captions.api_profile_id === edited.id && !config.captions.enabled, '字幕偏好保存错误');
  const caption = renderToStaticMarkup(createElement(CaptionTranslationSettings, {
    settings: captions, profiles: [], connected: true, busy: true, onOpenChange: noOp,
  }));
  check(caption.includes('翻译设置') && caption.includes('disabled'), '字幕忙碌时仍可打开翻译设置');

  return [
    '设置六类、外观与托盘独立保存、音频设备回退和断线禁用',
    '录音预览、取消、零删除、确认 token 与过期拒绝',
    'API 预设、草稿密钥、增删改、保存失败与 HTTP / Agent 候选',
    '模型配置、下载进度、取消、完成及资产就绪',
    '模板保存与预置恢复、字幕参数白名单及忙碌禁用',
  ];
}
