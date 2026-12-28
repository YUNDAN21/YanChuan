import { createElement } from 'react';
import { DownloadProgress, TaskProgress } from '../../ui/TaskProgress';
import { renderToStaticMarkup } from 'react-dom/server';
import { createMockRegistry } from '../../dev/mock';
import { initial } from '../../model';
import { createProfileDraft, agents, providers } from '../../protocol/apiProfilePreset';
import type { backend_call } from '../../protocol/client';
import type { BackendPayloads } from '../../protocol/events';
import type { ApiProfile, Configuration, ModelDownload } from '../../protocol/types';
import { CaptionTranslationSettings, ProfilesView, SettingsView } from './index';
import { RecordingRetention } from './RecordingRetention';
import { useAppUpdates } from './useAppUpdates';
import { AboutPage } from './AboutPage';
import type { SettingsViewProps } from './SettingsView';
import { diagnosticsConnectionState } from './SettingsView';
import { captionDraft, configureRecording, defaultTemplateBody, downloadProgress, recordingParams } from './settingsOperations';
import { checkTerms, parseTerms, readTermsFile, serializeTerms } from './lexicon';
import { cleanBook, exportBook, promptUsage, restoreBook, withEntries } from './lexiconBook';
import { fetchProfileCatalog, profileError } from '../../protocol/profileCatalog';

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

function SettingsFixture(props: Omit<SettingsViewProps, 'updates'>) {
  return createElement(SettingsView, { ...props, updates: useAppUpdates(props.version, false) });
}

function AboutFixture() {
  const updates = useAppUpdates('0.6.2', false);
  return createElement(AboutPage, { version: '0.6.2', updates: { ...updates, available: '0.7.0' } });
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

  const about = renderToStaticMarkup(createElement(AboutFixture));
  check(about.includes('GPL 3.0 许可证') && about.includes('每日自动检查') &&
    about.includes('发现新版本 0.7.0') && about.includes('/releases/tag/v0.7.0'), '关于页缺少软件许可或新版下载入口');
  const settings = renderToStaticMarkup(createElement(SettingsFixture, {
    configuration, active: false, connected: false, busy: false, version: '0.1.0', devices: [],
    selectedDevices: { microphone_id: null, system_id: null }, onSelectDevice: noOp, onRefreshDevices: noOp,
    onReconnect: noOp, onManageProfiles: noOp,
  }));
  const categories = ['外观与窗口', '音频设备', '发言人识别', '识别模型', 'AI 连接', '提示词模板', '诊断', '关于与更新'];
  check(categories.every((category, index) => settings.indexOf(category) > (index > 0 ? settings.indexOf(categories[index - 1]) : -1)),
    '设置分类缺失或顺序错误');
  check(/aria-label="深色主题"[^>]*disabled/.test(settings) && /role="switch"[^>]*disabled/.test(settings), '断线时主题或托盘控件仍可写');
  const connectedState = diagnosticsConnectionState(true, false);
  const timeoutState = diagnosticsConnectionState(true, true);
  const disconnectedState = diagnosticsConnectionState(false, false);
  check(!connectedState.canReconnect && connectedState.description === '已连接', '正常连接状态诊断结果错误');
  check(timeoutState.canReconnect && timeoutState.description.includes('响应超时'), '响应超时未允许重新连接或状态文案错误');
  check(disconnectedState.canReconnect && disconnectedState.description.includes('已断开'), '断线诊断状态错误');
  const timeoutSettings = renderToStaticMarkup(createElement(SettingsFixture, {
    configuration, active: false, connected: true, needsRefresh: true, openModelsRequest: 0, busy: false, version: '0.1.0', devices: [],
    selectedDevices: { microphone_id: null, system_id: null }, onSelectDevice: noOp, onRefreshDevices: noOp,
    onReconnect: noOp, onManageProfiles: noOp,
  }));
  check(timeoutSettings.includes('外观与窗口'), '传递新增设置属性时渲染异常');
  await mocks.call('window.configure', { close_to_tray: true });
  await mocks.call('appearance.set', { mode: 'dark' });
  check(config.close_to_tray && config.appearance === 'dark', '切换主题丢失托盘设置');
  const terms = parseTerms('\uFEFF灵枢\r\n延川字幕 → 言川字幕\n言传字幕\t言川字幕\nAI labs -> AI Labs\n');
  checkTerms(terms);
  check(terms.length === 4 && terms[0].alias === '' && terms[2].standard === '言川字幕', '词库批量格式解析错误');
  check(JSON.stringify(parseTerms(serializeTerms(terms))) === JSON.stringify(terms), '词库文本往返错误');
  const file = new Blob(['\uFEFF', serializeTerms(terms)], { type: 'text/plain' });
  check(JSON.stringify(parseTerms(await readTermsFile(file))) === JSON.stringify(terms), '词库导出后文件导入不一致');
  const tsv = await readTermsFile(new Blob(['延川字幕\t言川字幕\r\n']));
  check(parseTerms(tsv)[0].alias === '延川字幕', '制表符文件导入丢失易错写法');
  await expectError(() => readTermsFile(new Blob(['  \r\n'])), '没有词条');
  await expectError(() => readTermsFile(new Blob([new Uint8Array([0xff, 0xfe, 0x61, 0x00])])), 'UTF-8');
  await expectError(() => readTermsFile(new Blob(['a\0b'])), '无效字符');
  await expectError(() => readTermsFile(new Blob(['x'.repeat(1024 * 1024 + 1)])), '1 MB');
  await expectError(() => parseTerms('易错 → '), '格式');
  await expectError(() => checkTerms([...terms, terms[2]]), '重复');
  await expectError(() => checkTerms([...terms, { alias: '言传字幕', standard: '其他' }]), '冲突');
  await expectError(() => checkTerms([...terms, { alias: '灵枢', standard: '其他' }]), '冲突');
  await expectError(() => checkTerms([{ alias: '灵', standard: '灵枢' }]), '至少');
  const lexicon = { enabled: true, hints: true, entries: terms };
  await call('lexicon.save', { lexicon });
  check(JSON.stringify(await call('lexicon.get')) === JSON.stringify(lexicon), '词库设置未保存');
  check(!JSON.stringify(config).includes('言川字幕'), '词库泄露至公共配置');
  check(JSON.stringify(parseTerms(serializeTerms(terms, 'tsv'))) === JSON.stringify(terms), 'TSV 往返丢失词条');
  const base = await call('lexicon.book');
  const both = { ...base, active_group: '示例', groups: [{ name: '示例', entries: parseTerms('同音误写 → 标准短语') }] };
  const saved = await call('lexicon.saveBook', { book: both });
  check(saved.revision === base.revision + 1 && promptUsage(saved).words === 4, '专题合并提示数量错误');
  await expectError(() => call('lexicon.saveBook', { book: both }), '已更新');
  const backup = exportBook(saved);
  check(!backup.includes('"revision"') && exportBook(restoreBook(backup, 33)) === backup, 'JSON 词库备份往返丢失字段');
  check(restoreBook(backup, 33).revision === 33, '备份覆盖了本地版本号');
  const scoped = exportBook({ ...saved, cues: [' 场景短语 ', 'ASR'] });
  const restored = restoreBook(scoped, 37);
  check(!backup.includes('"cues"') && restored.cues?.join('/') === '场景短语/ASR' && restored.revision === 37 &&
    exportBook(restored) === scoped, '场景词未正确保存或恢复');
  check(exportBook({ ...restored, cues: [] }) === backup, '清空场景词后应兼容旧备份');
  await expectError(() => restoreBook(scoped.replace('"version": 2', '"version": 1'), 1), '格式无效');
  await expectError(() => restoreBook(scoped.replace('"ASR"', 'false'), 1), '格式无效');
  await expectError(() => restoreBook(scoped.replace('"场景短语"', '"ASR"'), 1), '场景词');
  for (const cues of [['场'], ['工作,学习'], ['场景', ''], ['会议', ' 会议'], ['字'.repeat(33)], Array(33).fill('场景')])
    await expectError(() => cleanBook({ ...saved, cues }), '场景词');
  await expectError(() => cleanBook(withEntries(saved, '示例', terms)), '重复');
  await expectError(() => cleanBook({ ...saved, active_group: '已移除' }), '已有专题');
  await expectError(() => cleanBook({ ...saved, groups: [...saved.groups, ...saved.groups] }), '重复');
  await expectError(() => restoreBook(backup.replace('"version": 1', '"version": 2'), 1), '格式无效');
  await expectError(() => restoreBook(backup.replace('"enabled": true', '"enabled": "true"'), 1), '格式无效');
  await expectError(() => restoreBook(backup.replace('"entries"', '"unknown"'), 1), '格式无效');
  await expectError(() => restoreBook('{}', 1), '格式无效');
  await expectError(() => restoreBook('示例私人词', 1), '格式无效');
  const retain = recordingParams('recent', '1');
  for (const invalid of ['', '0', '1000', '1.5']) {
    await expectError(() => recordingParams('recent', invalid), '1–999');
  }
  const preview = await mocks.call('recordings.preview', retain);
  check(preview.deletion_count > 0 && preview.total_bytes > 0, '录音预览未提供待删除范围');
  const afterCancel = await mocks.call('recordings.preview', retain);
  check(afterCancel.token === preview.token && config.recording_retention === 'none', '仅预览时改变了录音或保留设置');
  await expectError(() => configureRecording(retain, 'expired', call), '重新预览');
  const retained = await configureRecording({ ...retain, kbps: 64 }, preview.token, call);
  check(retained.recording_kbps === 64 && retained.recording_bytes_per_hour === 57_600_000, '每路 64 kbps 录音设置未保存');
  const quality = renderToStaticMarkup(createElement(RecordingRetention, { configuration: retained, connected: true, busy: false }));
  check(quality.includes('每路 64 kbps · Opus') && quality.includes('128 kbps') && quality.includes('57.6 MB'), '双路码率或容量估算错误');
  check(retained.recording_retention === 'recent' && retained.close_to_tray, '确认录音设置未保留其他配置');
  check((await mocks.call('recordings.preview', retain)).deletion_count === 0, '确认后未落实预览范围');
  const keepAll = recordingParams('all', '999');
  const noDeletion = await mocks.call('recordings.preview', keepAll);
  check(noDeletion.deletion_count === 0, '全部保留不应删除录音');
  const all = await configureRecording(keepAll, noDeletion.token, call);
  check(all.recording_kbps === 64, '仅修改保留方式不应重置录音音质');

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
    check(method === 'profiles.models' && (params[0] as { api_key: string }).api_key === synthetic && !Object.prototype.hasOwnProperty.call(params[0], 'profile_id'),
      '模型查询未使用草稿密钥或更改了协议');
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
  const defaultsSaved = await mocks.call('models.configure', { ...inventory.settings, device: 'cpu' });
  check(configured.join() === 'cpu', '未发出模型配置事件');
  check(defaultsSaved.settings.directory === null && defaultsSaved.directory === inventory.directory, '默认路径被写成显式目录');
  const custom = inventory.directory + '-custom';
  const changed = await mocks.call('models.configure', { ...defaultsSaved.settings, directory: custom });
  check(changed.directory === custom && changed.settings.directory === custom, '未保留指定的模型目录');
  const restoredModels = await mocks.call('models.configure', { ...changed.settings, directory: null });
  check(restoredModels.directory === inventory.directory && restoredModels.settings.directory === null, '清空后未恢复跟随默认目录');
  const began = await mocks.call('models.download', {});
  check(downloadProgress(began) === undefined, '未知下载总量应显示不定进度');
  const waiting = renderToStaticMarkup(createElement(TaskProgress, { name: '识别进度', label: '正在分析录音…' }));
  check(waiting.includes('<progress') && !waiting.includes('value=') && !waiting.includes('%'), '准备阶段不能显示虚构的百分比');
  for (const target of ['recognition', 'speakers'] as const) {
    const view = renderToStaticMarkup(createElement(DownloadProgress, {
      download: { state: 'downloading', message: 'model', target, current: 1_500_000, total: 6_000_000 },
    }));
    check(view.includes('25%') && view.includes('value="25"') && view.includes('1.5 MB / 6.0 MB'),
      '两类模型均需显示已下载大小、总大小和进度条');
  }
  await expectError(() => mocks.call('models.configure', inventory.settings), '模型下载中');
  if (began.generation === undefined) throw new Error('下载缺少任务编号');
  check(!await mocks.call('models.cancel', { target: 'speakers', generation: began.generation }), '不能取消其他下载目标');
  check(!await mocks.call('models.cancel', { target: 'recognition', generation: began.generation - 1 }), '不能取消过期任务');
  await mocks.call('models.cancel', { target: 'recognition', generation: began.generation });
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
    '自定义词库导入、导出、重复、冲突与独立保存',
    '设置八类、外观与托盘独立保存、音频设备回退和断线禁用',
    '录音预览、取消、零删除、确认 token 与过期拒绝',
    'API 预设、草稿密钥、增删改、保存失败与 HTTP / Agent 候选',
    '模型配置、下载进度、取消、完成及资产就绪',
    '模板保存与预置恢复、字幕参数白名单及忙碌禁用',
  ];
}
