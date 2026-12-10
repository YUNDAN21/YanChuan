import { useEffect, useRef, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { Configuration, RecordingRetentionPreview } from '../../protocol/types';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { configureRecording, errorMessage, recordingParams } from './settingsOperations';

type RetentionParams = ReturnType<typeof recordingParams>;
type PendingConfirmation = { params: RetentionParams; preview: RecordingRetentionPreview };

export function RecordingRetention({ configuration, connected, busy }: {
  configuration: Configuration; connected: boolean; busy: boolean;
}) {
  const { recording_retention: savedMode, recording_retention_count: savedCount } = configuration;
  const [mode, setMode] = useState(savedMode);
  const [count, setCount] = useState(String(savedCount));
  const [saving, setSaving] = useState(false);
  const [confirmation, setConfirmation] = useState<PendingConfirmation | null>(null);
  const [error, setError] = useState('');
  const connection = useRef(0);
  const locked = !connected || busy || saving || confirmation !== null;

  useEffect(() => { setMode(savedMode); setCount(String(savedCount)); }, [savedMode, savedCount]);
  useEffect(() => {
    if (!connected) setConfirmation(null);
    return () => { connection.current++; };
  }, [connected]);

  function restoreDraft() { setMode(savedMode); setCount(String(savedCount)); setConfirmation(null); }

  async function save(pending?: PendingConfirmation) {
    if (!connected || busy || saving) return;
    let params: RetentionParams;
    try {
      params = pending?.params ?? recordingParams(mode, count);
    } catch (failure) {
      setError(errorMessage(failure));
      return;
    }
    const before = connection.current;
    setError('');
    setSaving(true);
    try {
      const preview = pending?.preview ?? await backend_call('recordings.preview', params);
      if (before !== connection.current) return;
      if (!pending && preview.deletion_count > 0) {
        setConfirmation({ params, preview });
        return;
      }
      const saved = await configureRecording(params, preview.token);
      if (before !== connection.current) return;
      setMode(saved.recording_retention);
      setCount(String(saved.recording_retention_count));
      setConfirmation(null);
    } catch (failure) {
      if (before === connection.current) {
        restoreDraft();
        setError(errorMessage(failure));
      }
    } finally { setSaving(false); }
  }

  return <>
    <h2>保存原始录音</h2>
    <form className="ft-settings-card ft-settings-retention" noValidate onSubmit={event => { event.preventDefault(); void save(); }}>
      <div className="ft-settings-inline">
        <select className="ui-select" aria-label="保存原始录音" value={mode} disabled={locked}
          onChange={event => setMode(event.currentTarget.value as typeof mode)}>
          <option value="none">不保存</option><option value="recent">保留最近 N 场</option><option value="all">全部保留</option>
        </select>
        {mode === 'recent' && <input className="ui-input" aria-label="保留最近多少场录音" type="number" min={1} max={999} step={1}
          value={count} disabled={locked} onChange={event => setCount(event.currentTarget.value)} />}
        <button className="ui-button" type="submit" disabled={locked}>保存</button>
      </div>
      <p>仅会议实时录音；单声道 16 kHz、16-bit WAV，每小时约 {(configuration.recording_bytes_per_hour / 1_000_000).toFixed(1)} MB。<br />
        存放位置：{configuration.recording_directory} 下各会议目录。清理只删除录音，会议内容保留。<br />
        保存方式从新会议生效；改为不保存时，当前录音仍会保留。</p>
      {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    </form>
    {connected && confirmation && <Modal title="删除较早的原始录音？" role="alertdialog" onClose={() => { if (!saving) restoreDraft(); }}
      description={<>将删除 {confirmation.preview.deletion_count} 个较早的录音，共 {(confirmation.preview.total_bytes / 1_000_000).toFixed(2)} MB，删除后不可恢复。会议原文、总结、问答和笔记保留。</>}
      footer={<>
        <button className="ui-button accent" disabled={busy || saving} onClick={() => void save(confirmation)}>删除录音并保存</button>
        <button className="ui-button" data-modal-focus disabled={saving} onClick={restoreDraft}>取消</button>
      </>} />}
  </>;
}
