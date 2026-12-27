import { useEffect, useRef, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { ApiProfile, CaptionSettings } from '../../protocol/types';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { captionDraft, errorMessage } from './settingsOperations';

export interface CaptionTranslationSettingsProps {
  settings: CaptionSettings;
  profiles: Pick<ApiProfile, 'id' | 'name'>[];
  connected: boolean;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
}

export function CaptionTranslationSettings({ settings, profiles, connected, busy, onOpenChange }: CaptionTranslationSettingsProps) {
  const [draft, setDraft] = useState<CaptionSettings | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const open = useRef(false);
  const change = useRef(onOpenChange);
  const disabled = !connected || busy || saving;

  useEffect(() => { change.current = onOpenChange; }, [onOpenChange]);
  useEffect(() => () => { if (open.current) { open.current = false; change.current(false); } }, []);

  function show() {
    if (disabled || open.current) return;
    open.current = true;
    setDraft(captionDraft(settings, profiles));
    setError('');
    onOpenChange(true);
  }

  function close() {
    if (!open.current) return;
    open.current = false;
    setDraft(null);
    onOpenChange(false);
  }

  function update(patch: Partial<CaptionSettings>) {
    setDraft(value => value && { ...value, ...patch });
  }

  async function save() {
    if (!draft || disabled) return;
    setSaving(true);
    setError('');
    try {
      await backend_call('captions.configure', captionDraft(draft, profiles));
      close();
    } catch (failure) {
      setError(errorMessage(failure));
    } finally { setSaving(false); }
  }

  return <>
    <IconButton label="翻译设置" glyph="&#xF2B7;" disabled={disabled} onClick={show} />
    {draft && <Modal title="字幕翻译" className="ft-settings-caption-modal" busy={saving} backdropClose={false} onClose={() => { if (!saving) close(); }}
      footer={<>
        <button type="button" className="ui-button accent" disabled={disabled} onClick={() => void save()}>保存</button>
        <button type="button" className="ui-button" data-modal-close disabled={saving} onClick={close}>取消</button>
      </>}>
      <div className="ft-settings-modal-body">
        <fieldset className="ft-settings-fields" disabled={disabled}>
          <label className="ft-settings-check">
            <input type="checkbox" checked={draft.enabled} onChange={event => update({ enabled: event.currentTarget.checked })} />自动翻译实时字幕
          </label>
          <label className="ft-settings-field">显示方式
            <select className="ui-select" value={draft.display_mode}
              onChange={event => update({ display_mode: event.currentTarget.value as CaptionSettings['display_mode'] })}>
              <option value="original">仅原文</option><option value="bilingual">双语 · 上原文，下译文</option><option value="translated">仅译文</option>
            </select>
          </label>
          <label className="ft-settings-field">目标语言
            <select className="ui-select" value={draft.target_language} onChange={event => update({ target_language: event.currentTarget.value })}>
              <option value="zh">简体中文</option><option value="ja">日本語</option><option value="en">English</option>
            </select>
          </label>
          <label className="ft-settings-field">翻译 API
            <select className="ui-select" value={captionDraft(draft, profiles).api_profile_id ?? ''}
              onChange={event => update({ api_profile_id: event.currentTarget.value || null })}>
              <option value="">跟随当前 API 选择</option>
              {profiles.map(profile => <option key={profile.id} value={profile.id}>{profile.name}</option>)}
            </select>
          </label>
        </fieldset>
        <p className="ft-settings-help">翻译保留原始字幕。打开字幕或保存设置时，最多补译最近 8 条。翻译失败时，请检查 API 配置并重新保存。</p>
        {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
      </div>
    </Modal>}
  </>;
}
