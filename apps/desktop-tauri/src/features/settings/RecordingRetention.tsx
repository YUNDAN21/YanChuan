import { useEffect, useRef, useState } from 'react';
import { OPUS_TRACK_KBPS, recordingBytesPerHour, type RecordingKbps } from '../../protocol/recording';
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
  const savedQuality = configuration.recording_kbps ?? 0;
  const [quality, setQuality] = useState<RecordingKbps>(savedQuality);
  useEffect(() => setQuality(savedQuality), [savedQuality]);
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

  function restoreDraft() { setQuality(savedQuality); setMode(savedMode); setCount(String(savedCount)); setConfirmation(null); }

  async function save(pending?: PendingConfirmation) {
    if (!connected || busy || saving) return;
    let params: RetentionParams;
    try {
      params = pending?.params ?? recordingParams(mode, mode === 'recent' ? count : String(savedCount));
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
      const saved = await configureRecording({ ...params, kbps: quality }, preview.token);
      if (before !== connection.current) return;
      setMode(saved.recording_retention);
      setQuality(saved.recording_kbps ?? 0);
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
          <option value="none">不保存</option><option value="recent">仅保留最近的录音</option><option value="all">全部保留</option>
        </select>
        {mode === 'recent' && <><input className="ui-input" aria-label="保留最近多少场录音" type="number" min={1} max={999} step={1}
          value={count} disabled={locked} onChange={event => setCount(event.currentTarget.value)} /><span>场</span></>}
        {mode !== 'none' && <label>录音音质　<select className="ui-select" aria-label="录音音质" value={quality}
          disabled={locked} onChange={e => {
            const selected = Number(e.currentTarget.value);
            setQuality(OPUS_TRACK_KBPS.find(k => k === selected) ?? 0);
          }}>
          <option value={0}>原音 · WAV</option>
          {OPUS_TRACK_KBPS.map(k => <option key={k} value={k}>每路 {k} kbps · Opus</option>)}
        </select></label>}
        <button className="ui-button" type="submit" disabled={locked}>保存</button>
      </div>
      <p>仅适用于实时录制。{mode !== 'none' && <>麦克风与系统声音分轨保存，回听时可切换音源。<br />
        双路{quality !== 0 && `合计 ${quality * 2} kbps，`}每小时约 {(recordingBytesPerHour(quality) / 1_000_000).toFixed(1)} MB。{quality !== 0 &&
          '会后使用本机 FFmpeg 压缩，实际大小随内容变化。较低码率可能影响会后发言人识别。'}<br /></>}
        录音按会议保存在 {configuration.recording_directory}。清理录音不影响会议记录。<br />
        新设置从下次录制起生效。选择「不保存」仍会保留当前录音。</p>
      {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    </form>
    {connected && confirmation && <Modal title="删除较早的原始录音？" role="alertdialog" busy={saving} backdropClose={false} onClose={() => { if (!saving) restoreDraft(); }}
      description={<>将删除 {confirmation.preview.deletion_count} 个较早的录音，共 {(confirmation.preview.total_bytes / 1_000_000).toFixed(2)} MB，删除后不可恢复。会议原文、总结、问答和笔记保留。</>}
      footer={<>
        <button type="button" className="ui-button accent" disabled={busy || saving} onClick={() => void save(confirmation)}>删除录音并保存</button>
        <button type="button" className="ui-button" data-modal-focus disabled={saving} onClick={restoreDraft}>取消</button>
      </>} />}
  </>;
}
