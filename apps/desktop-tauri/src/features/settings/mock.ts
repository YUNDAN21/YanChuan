import type { BrowserMockSource, EmitMockEvent, RegisterMock } from '../../dev/mock';
import { initial } from '../../model';
import { backend_call, type LexiconBook } from '../../protocol/client';
import type { Configuration, ModelDownload, ModelInventory, PromptTemplate } from '../../protocol/types';
import { recordingBytesPerHour } from '../../protocol/recording';
import { usesLocalAgent } from '../../protocol/profileCatalog';

const defaultTemplates: PromptTemplate[] = [
  { id: 'general', name: '通用会议', prompt: '总结会议议题、主要讨论、决定与待办。' },
  { id: 'standup', name: '项目例会', prompt: '总结各项进展、阻塞和下一步。' },
  { id: 'interview', name: '访谈记录', prompt: '梳理讨论主题、受访者观点和待核实事项。' },
  { id: 'lecture', name: '课程笔记', prompt: '梳理主要概念、关键例子和思考题。' },
];
const fixtureRoot = 'TAURI_UI_PREVIEW_FIXTURE';
const readBase = () => typeof window === 'undefined' ? Promise.resolve(initial.configuration) : backend_call('configuration.get');

export function registerBrowserMocks(register: RegisterMock, source: BrowserMockSource) {
  registerMocks(register, async () => source.configuration());
}

export function registerMocks(register: RegisterMock, loadConfiguration = readBase, downloadStepMs = 500) {
  let vocabulary: LexiconBook = {
    revision: 0, universal: { enabled: false, hints: true, guarded: true, entries: [] }, active_group: null, groups: [],
  };
  register('lexicon.get', async () => structuredClone(vocabulary.universal));
  register('lexicon.save', async ({ lexicon }) => {
    vocabulary.universal = structuredClone(lexicon);
    vocabulary.revision++;
    return true;
  });
  register('lexicon.book', async () => structuredClone(vocabulary));
  register('lexicon.saveBook', async ({ book }) => {
    if (book.revision !== vocabulary.revision) throw new Error('词库已更新，请重新读取后再保存。');
    vocabulary = structuredClone({ ...book, revision: book.revision + 1 });
    return structuredClone(vocabulary);
  });
  register('lexicon.review', async () => []);
  const overrides: Partial<Configuration> = {};
  const inventory: ModelInventory = {
    settings: { device: 'vulkan', selected_model: 'preview-asr', source: 'huggingface', directory: null, model_file: null },
    directory: fixtureRoot + '/models', runtime: 'crispasr', sources: ['huggingface', 'modelscope'],
    assets: [
      { id: 'preview-asr', name: 'Qwen3-ASR Q8（开发预览）', kind: 'asr', ready: false, path: '' },
      { id: 'preview-vad', name: '分段模型（开发预览）', kind: 'vad', ready: false, path: '' },
    ],
    download: { state: 'idle', message: '' },
  };
  let recordings = 2;
  let timer: ReturnType<typeof setInterval> | undefined;

  async function configure(patch: Partial<Configuration>, emit: EmitMockEvent) {
    const base = await loadConfiguration();
    Object.assign(overrides, patch);
    const configuration = {
      ...base, recording_directory: base.recording_directory || fixtureRoot + '/meetings', ...overrides,
    };
    emit('configuration', structuredClone(configuration));
    return structuredClone(configuration);
  }

  function preview(mode: Configuration['recording_retention'], count: number) {
    if (!Number.isInteger(count) || count < 1 || count > 999) throw new Error('录音保留数量须为 1–999 的整数');
    const deletion_count = mode === 'none' ? recordings : mode === 'recent' ? Math.max(0, recordings - count) : 0;
    return { token: [mode, count, recordings].join(':'), deletion_count, total_bytes: deletion_count * 16_000 };
  }

  let generation = 0;
  function updateDownload(value: ModelDownload, emit: EmitMockEvent) {
    value = { ...value, target: 'recognition', generation };
    inventory.download = value;
    emit('models.download', { ...value });
    return { ...value };
  }

  register('devices.list', () => [
    { id: 'preview-system', name: '扬声器（开发预览）', kind: 'system' },
    { id: 'preview-microphone', name: '麦克风（开发预览）', kind: 'microphone' },
  ]);
  register('window.configure', async ({ close_to_tray }, emit) => { await configure({ close_to_tray }, emit); return true; });
  register('appearance.set', async ({ mode }, emit) => { await configure({ appearance: mode }, emit); return true; });
  register('recordings.preview', ({ mode, count = 10 }) => preview(mode, count));
  register('recordings.configure', async ({ mode, count = 10, confirmation, kbps }, emit) => {
    const planned = preview(mode, count);
    if (planned.deletion_count > 0 && planned.token !== confirmation) throw new Error('待清理录音已变化，请重新预览后确认。');
    recordings -= planned.deletion_count;
    return configure({
      recording_retention: mode, recording_retention_count: count,
      ...(kbps !== undefined && { recording_kbps: kbps, recording_bytes_per_hour: recordingBytesPerHour(kbps) }),
    }, emit);
  });
  register('profiles.save', async ({ profiles, selected_id }, emit) => {
    if (!profiles.length) throw new Error('至少保留一个 API 配置');
    if (profiles.some(profile => !profile.name.trim())) throw new Error('API 配置名称不能为空');
    if (!profiles.some(profile => profile.id === selected_id)) throw new Error('API 配置不存在');
    if (profiles.some(profile => !usesLocalAgent(profile) && !/^https?:\/\/[^\s/]+/.test(profile.base_url))) {
      throw new Error('总结 API 地址无效，请填写不含密钥或查询参数的 HTTP(S) 地址');
    }
    await configure({ api_profiles: structuredClone(profiles), selected_api_profile: selected_id }, emit);
    return true;
  });
  register('profiles.models', ({ base_url }) => {
    if (!/^https?:\/\/[^\s/]+/.test(base_url)) throw new Error('总结 API 地址无效，请填写不含密钥或查询参数的 HTTP(S) 地址');
    return ['fixture-chat', 'fixture-reasoning'];
  });
  register('profiles.agent_catalog', ({ connection, executable, include_models = true }) => ({
    executable: executable || fixtureRoot + '/bin/' + connection, default_model: 'fixture-agent',
    models: include_models ? [{ id: 'fixture-agent', label: 'Agent（开发预览）' }] : [],
  }));
  register('models.list', () => structuredClone(inventory));
  register('models.configure', ({ directory, ...settings }, emit) => {
    if (inventory.download.state === 'downloading') throw new Error('模型下载中，请先取消或等待完成');
    inventory.settings = { ...inventory.settings, ...settings, directory: directory ?? null };
    inventory.directory = directory ?? fixtureRoot + '/models';
    emit('models.configured', { device: inventory.settings.device });
    return structuredClone(inventory);
  });
  register('models.download', (_params, emit) => {
    if (timer !== undefined) return { ...inventory.download };
    generation++;
    const result = updateDownload({ state: 'downloading', message: '正在下载模型…', current: 0, total: 0 }, emit);
    let current = 0;
    timer = setInterval(() => {
      current += 25;
      if (current < 100) {
        updateDownload({ state: 'downloading', message: '正在下载模型…', current, total: 100 }, emit);
        return;
      }
      clearInterval(timer);
      timer = undefined;
      inventory.assets.forEach(asset => { asset.ready = true; });
      updateDownload({ state: 'completed', message: '模型下载完成', current: 100, total: 100 }, emit);
    }, downloadStepMs);
    return result;
  });
  register('models.cancel', (params, emit) => {
    if (timer === undefined || params.target !== 'recognition' || params.generation !== generation) return false;
    clearInterval(timer);
    timer = undefined;
    updateDownload({ state: 'cancelled', message: '已取消模型下载' }, emit);
    return true;
  });
  register('templates.defaults', () => structuredClone(defaultTemplates));
  register('templates.save', async ({ templates, selected_id }, emit) => {
    if (!templates.length) throw new Error('至少保留一个提示词模板');
    if (templates.some(template => !template.name.trim())) throw new Error('模板名称不能为空');
    if (templates.some(template => !template.prompt.trim())) throw new Error('总结提示词不能为空');
    if (!templates.some(template => template.id === selected_id)) throw new Error('提示词模板不存在');
    await configure({ prompt_templates: structuredClone(templates), selected_prompt_template: selected_id }, emit);
    return true;
  });
  register('captions.configure', async (captions, emit) => { await configure({ captions: { ...captions } }, emit); return true; });
}
