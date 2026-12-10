import type { ApiProfile, CaptionSettings, Configuration, DeviceInfo } from '../../protocol/types';
import type { DesktopSnapshot } from '../../model';
import { IconButton } from '../../ui/IconButton';

export interface SettingsViewProps {
  configuration: Configuration;
  connected: boolean;
  active: boolean;
  busy: boolean;
  version: string;
  devices: DeviceInfo[];
  selectedDevices: DesktopSnapshot['selectedDevices'];
  onSelectDevice: (kind: 'microphone' | 'system', id: string | null) => void;
  onRefreshDevices: () => void;
  onReconnect: () => void;
  onManageProfiles: () => void;
}

export function SettingsView({ connected, active, busy, devices, selectedDevices, onSelectDevice, onRefreshDevices, onManageProfiles }: SettingsViewProps) {
  return <section className="ft-settings-view">
    <h2>外观与窗口</h2>
    <h2>音频设备</h2>
    <div className="ft-settings-card"><i className="ui-glyph" aria-hidden="true"></i>
      <div><strong>麦克风</strong><p>录制“麦克风”或“系统 + 麦克风”时使用</p></div>
      <select className="ui-select" aria-label="麦克风" value={selectedDevices.microphone_id ?? ''} disabled={!connected || active}
        onChange={event => onSelectDevice('microphone', event.target.value || null)}>
        <option value="">默认麦克风</option>
        {devices.filter(device => device.kind === 'microphone').map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
      </select>
    </div>
    <div className="ft-settings-card"><i className="ui-glyph" aria-hidden="true"></i>
      <div><strong>系统声音</strong><p>通过 WASAPI 回环采集电脑播放的声音</p></div>
      <select className="ui-select" aria-label="系统声音设备" value={selectedDevices.system_id ?? ''} disabled={!connected || active}
        onChange={event => onSelectDevice('system', event.target.value || null)}>
        <option value="">默认系统设备</option>
        {devices.filter(device => device.kind === 'system').map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
      </select>
    </div>
    <div className="ft-settings-actions">
      <button className="ui-button" disabled={!connected || active || busy} onClick={onRefreshDevices}>
        <i className="ui-glyph" aria-hidden="true"></i>刷新设备列表
      </button>
      <p>新录音开始时使用这里选择的设备；未选择时跟随系统默认设备。</p>
    </div>
    <h2 className="ft-settings-section">AI 连接</h2>
    <button className="ui-button" onClick={onManageProfiles}>管理连接</button>
  </section>;
}

export interface ProfilesViewProps { configuration: Configuration; connected: boolean; onBack: () => void }
export function ProfilesView({ configuration }: ProfilesViewProps) {
  return <section className="ft-settings-view" aria-label="API 配置">
    {configuration.api_profiles.map(profile => <p key={profile.id}>{profile.name}</p>)}
  </section>;
}

export interface CaptionTranslationSettingsProps {
  settings: CaptionSettings;
  profiles: Pick<ApiProfile, 'id' | 'name'>[];
  connected: boolean;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
}
export function CaptionTranslationSettings(_props: CaptionTranslationSettingsProps) {
  return <IconButton label="翻译设置" glyph="" disabled />;
}
