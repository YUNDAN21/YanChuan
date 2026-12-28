import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import type { Configuration, DeviceInfo } from '../../protocol/types';
import { backend_call, open_backend_log } from '../../protocol/client';
import type { DesktopSnapshot } from '../../model';
import { run } from '../../state/actions';
import { AboutPage } from './AboutPage';
import type { AppUpdates } from './useAppUpdates';
import { ModelManagement } from './ModelManagement';
import { RecordingRetention } from './RecordingRetention';
import { LexiconEditor } from './LexiconEditor';
import { TemplateEditor } from './TemplateEditor';
import { usesLocalAgent } from '../../protocol/profileCatalog';

export interface SettingsViewProps {
  configuration: Configuration;
  meetingId?: string;
  connected: boolean;
  needsRefresh?: boolean;
  openModelsRequest?: number;
  active: boolean;
  busy: boolean;
  version: string;
  updates: AppUpdates;
  devices: DeviceInfo[];
  selectedDevices: DesktopSnapshot['selectedDevices'];
  onSelectDevice: (kind: 'microphone' | 'system', id: string | null) => void;
  onRefreshDevices: () => void;
  onReconnect: () => void;
  onManageProfiles: () => void;
  onVoices?: () => void;
  identify?: boolean;
  onIdentify?: (enabled: boolean) => void;
}

export function diagnosticsConnectionState(connected: boolean, needsRefresh?: boolean) {
  if (!connected) {
    return { description: '已断开，选择「重新连接」可重启服务', canReconnect: true };
  }
  if (needsRefresh) {
    return { description: '响应超时，选择「重新连接」可刷新状态并恢复连接', canReconnect: true };
  }
  return { description: '已连接', canReconnect: false };
}

const categories = [
  ['appearance', '外观与窗口', '\uE790'],
  ['audio', '音频设备', '\uE720'],
  ['speakers', '发言人识别', '\uE716'],
  ['models', '识别模型', '\uE950'],
  ['ai', 'AI 连接', '\uE774'],
  ['templates', '提示词模板', '\uE8A5'],
  ['diagnostics', '诊断', '\uE9D9'],
  ['about', '关于与更新', '\uE946'],
] as const;
type Category = typeof categories[number][0];
let lastCategory: Category = 'appearance';
let focusManageProfiles = false;

function Glyph({ children }: { children: string }) {
  return <i className="ui-glyph" aria-hidden="true">{children}</i>;
}

function SettingCard({ glyph, title, description, children }: {
  glyph: string; title: string; description: string; children: ReactNode;
}) {
  return <div className="ft-settings-card">
    <Glyph>{glyph}</Glyph>
    <div className="ft-settings-card-text"><strong>{title}</strong><p>{description}</p></div>
    <div className="ft-settings-card-control">{children}</div>
  </div>;
}

export function SettingsView({
  configuration, connected, needsRefresh, openModelsRequest, active, busy, version, updates, devices, selectedDevices, meetingId,
  onSelectDevice, onRefreshDevices, onReconnect, onManageProfiles, onVoices, identify, onIdentify,
}: SettingsViewProps) {
  const initialOpenModels = Boolean(openModelsRequest && openModelsRequest > 0);
  const [category, setCategory] = useState<Category>(() => {
    if (initialOpenModels) {
      lastCategory = 'models';
      return 'models';
    }
    return lastCategory;
  });
  const [dialog, setDialog] = useState<'models' | 'templates' | 'lexicon' | null>(() =>
    initialOpenModels ? 'models' : null,
  );
  const handledModelsRequest = useRef(initialOpenModels ? openModelsRequest! : 0);
  const manageProfiles = useRef<HTMLButtonElement>(null);
  const locked = !connected || busy;
  const connectionState = diagnosticsConnectionState(connected, needsRefresh);
  const { microphone_id: microphone, system_id: system } = selectedDevices;

  useEffect(() => {
    const next = openModelsRequest ?? 0;
    if (next <= 0) {
      handledModelsRequest.current = 0;
      return;
    }
    if (next === handledModelsRequest.current) return;
    handledModelsRequest.current = next;
    lastCategory = 'models';
    setCategory('models');
    setDialog('models');
  }, [openModelsRequest]);

  useEffect(() => {
    if (category === 'audio' && connected) onRefreshDevices();
  }, [category, connected, onRefreshDevices]);

  useLayoutEffect(() => {
    if (focusManageProfiles && manageProfiles.current) {
      focusManageProfiles = false;
      manageProfiles.current.focus();
    }
  }, []);

  function selectCategory(next: Category) {
    if (category === next) return;
    lastCategory = next;
    setCategory(next);
  }

  const profile = configuration.api_profiles.find(item => item.id === configuration.selected_api_profile);
  const template = configuration.prompt_templates.find(item => item.id === configuration.selected_prompt_template);
  const profileModel = profile?.model || (profile && usesLocalAgent(profile) ? '默认模型' : '');
  const profileSummary = profile
    ? '当前：' + profile.name + (profileModel ? ' · ' + profileModel : '') + ' · 共 ' + configuration.api_profiles.length + ' 个配置'
    : '尚未配置';
  const templateSummary = (template ? '当前：' + template.name + ' · ' : '') + '共 ' + configuration.prompt_templates.length + ' 个模板';

  return <section className="ft-settings-view ft-settings-layout">
    <nav className="ft-settings-nav" aria-label="设置分类">
      {categories.map(([id, label, glyph]) => <button key={id} className="ui-button"
        aria-current={id === category ? 'true' : undefined} onClick={() => selectCategory(id)}>
        <Glyph>{glyph}</Glyph>{label}
      </button>)}
    </nav>
    <div className="ft-settings-content">
      {category === 'appearance' && <>
        <h2>外观</h2>
        <SettingCard glyph="&#xE790;" title="主题" description="同时应用到主窗口和实时字幕窗">
          <div className="ft-settings-theme">
            {(['light', 'dark'] as const).map(mode => <button key={mode} className="ui-button"
              aria-label={mode === 'light' ? '浅色主题' : '深色主题'} aria-pressed={configuration.appearance === mode}
              disabled={locked} onClick={() => {
                if (mode !== configuration.appearance) void run(() => backend_call('appearance.set', { mode }));
              }}>{mode === 'light' ? '浅色' : '深色'}</button>)}
          </div>
        </SettingCard>
        <h2>窗口</h2>
        <SettingCard glyph="&#xE7F4;" title="关闭窗口后保留在托盘"
          description="关闭窗口后继续录音。单击托盘图标恢复窗口，右键选择「退出」可保存并退出">
          <button className="ui-button ft-settings-switch" role="switch" aria-checked={configuration.close_to_tray}
            aria-label="关闭窗口后保留在托盘" disabled={locked}
            onClick={() => void run(() => backend_call('window.configure', { close_to_tray: !configuration.close_to_tray }))}>
            <span aria-hidden="true" />{configuration.close_to_tray ? '开启' : '关闭'}
          </button>
        </SettingCard>
      </>}
      {category === 'audio' && <>
        <RecordingRetention configuration={configuration} connected={connected} busy={busy} />
        <h2>音频设备</h2>
        {([
          ['microphone', '麦克风', '麦克风', '录制“麦克风”或“系统 + 麦克风”时使用', '\uE720', microphone],
          ['system', '系统声音', '系统声音设备', '录制电脑播放的声音，包括远端参会人的语音', '\uE767', system],
        ] as const).map(([kind, title, label, description, glyph, selected]) =>
          <SettingCard key={kind} glyph={glyph} title={title} description={description}>
            <select className="ui-select ft-settings-device" aria-label={label} value={selected ?? ''} disabled={locked || active}
              onChange={event => onSelectDevice(kind, event.currentTarget.value || null)}>
              <option value="">跟随系统默认设备</option>
              {devices.filter(device => device.kind === kind && device.id).map(device =>
                <option key={device.id} value={device.id}>{device.name}</option>)}
            </select>
          </SettingCard>)}
        <div className="ft-settings-actions">
          <button className="ui-button" disabled={locked || active} onClick={onRefreshDevices}><Glyph>{'\uE72C'}</Glyph>刷新设备列表</button>
          <p>设备选择从下次录制起生效。未选择时使用系统默认设备。</p>
        </div>
      </>}
      {category === 'speakers' && <>
        <h2>发言人识别</h2>
        <SettingCard glyph="&#xE716;" title="自动区分发言人" description="录制和导入时按声音分组，无需填写参会人名单。关闭声纹识别仍可区分发言人。">
          <button className="ui-button ft-settings-switch" role="switch" aria-checked={!!identify}
            aria-label="自动区分发言人" disabled={locked || active || !onIdentify || !onVoices}
            onClick={() => onIdentify?.(!identify)}><span aria-hidden="true" />{identify ? '开启' : '关闭'}</button>
        </SettingCard>
        <SettingCard glyph="&#xE950;" title="声纹库与模型" description="添加或管理本机声纹，下载声纹识别模型。">
          <button className="ui-button" disabled={locked || !onVoices} onClick={onVoices}>声纹库与模型…</button>
        </SettingCard>
      </>}
      {category === 'models' && <>
        <h2>识别模型</h2>
        <SettingCard glyph="&#xE950;" title="本地识别模型" description="下载、切换识别模型，选择运行设备与下载源">
          <button className="ui-button" disabled={locked} onClick={() => setDialog('models')}>管理识别模型…</button>
        </SettingCard>

        <SettingCard glyph="&#xE82D;" title="自定义词库" description="添加常用词和专业术语，纠正常见识别错误">
          <button className="ui-button" disabled={locked} onClick={() => setDialog('lexicon')}>管理词库…</button>
        </SettingCard>
      </>}
      {category === 'ai' && <>
        <h2>AI 连接</h2>
        <SettingCard glyph="&#xE774;" title="API 配置" description={profileSummary}>
          <button ref={manageProfiles} className="ui-button" disabled={locked} onClick={() => {
            focusManageProfiles = true;
            onManageProfiles();
          }}>管理连接</button>
        </SettingCard>
        <p>此连接用于 AI 总结。会议问答的连接、模型和思考强度可在输入框旁单独设置。</p>
      </>}
      {category === 'templates' && <>
        <h2>提示词模板</h2>
        <SettingCard glyph="&#xE8A5;" title="总结提示词" description={templateSummary}>
          <button className="ui-button" disabled={locked} onClick={() => setDialog('templates')}>编辑模板…</button>
        </SettingCard>
      </>}
      {category === 'about' && <AboutPage version={version} updates={updates} />}
      {category === 'diagnostics' && <>
        <h2>诊断</h2>
        <SettingCard glyph="&#xE946;" title={version ? '言川 ' + version : '言川'} description="本地识别 · 遇到问题时可打开诊断日志">
          <button className="ui-button" disabled={busy} onClick={() => void run(open_backend_log)}><Glyph>{'\uE9D9'}</Glyph>打开诊断日志</button>
        </SettingCard>
        <SettingCard glyph="&#xE703;" title="本地识别服务" description={connectionState.description}>
          <button className="ui-button" disabled={!connectionState.canReconnect || busy} onClick={onReconnect}>重新连接</button>
        </SettingCard>
      </>}
    </div>
    {dialog === 'models' && <ModelManagement connected={connected} active={active} onClose={() => setDialog(null)} />}
    {dialog === 'lexicon' && <LexiconEditor connected={connected} meetingId={meetingId} onClose={() => setDialog(null)} />}
    {dialog === 'templates' && <TemplateEditor configuration={configuration} connected={connected} onClose={() => setDialog(null)} />}
  </section>;
}
