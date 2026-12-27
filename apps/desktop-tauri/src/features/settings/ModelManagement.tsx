import { useEffect, useRef, useState } from 'react';
import { backend_call, pick_folder, pick_model_file } from '../../protocol/client';
import type { ModelDownload, ModelInventory, ModelPreferences } from '../../protocol/types';
import { subscribeEvent } from '../../state/events';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { DownloadProgress } from '../../ui/TaskProgress';
import { errorMessage } from './settingsOperations';

function sourcesFor(inventory: ModelInventory) {
  return inventory.sources?.length ? inventory.sources : ['huggingface'];
}

// Remember only a requested download while the active configuration is unchanged.
let downloadingDraft: { base: string; selection: ModelPreferences } | undefined;
function modelDraft(inventory: ModelInventory): ModelPreferences {
  const sources = sourcesFor(inventory);
  return {
    ...inventory.settings,
    source: sources.includes(inventory.settings.source) ? inventory.settings.source : sources[0],
  };
}

export function ModelManagement({ connected, active, onClose }: { connected: boolean; active: boolean; onClose: () => void }) {
  const [inventory, setInventory] = useState<ModelInventory | null>(null);
  const [draft, setDraft] = useState<ModelPreferences | null>(null);
  const [download, setDownload] = useState<ModelDownload | null>(null);
  const [loading, setLoading] = useState(connected);
  const [operation, setOperation] = useState<'save' | 'download' | 'cancel' | 'pick' | null>(null);
  const [error, setError] = useState('');
  const connection = useRef(0);
  const inventoryRequest = useRef(0);
  const downloadRevision = useRef(0);
  const pending = useRef<typeof operation>(null);
  const downloading = download?.state === 'downloading';
  const editable = connected && !active && !downloading && !operation && !loading && !!draft?.selected_model;
  const native = inventory ? (inventory.runtime ?? 'crispasr').startsWith('crispasr') : false;
  const status = download?.state === 'completed' && download.target !== 'speakers' ? '下载完成。选择「保存并使用」以启用当前配置。' : download?.message || '选择模型和目录后，可下载或直接使用已有模型';

  async function refresh() {
    const request = ++inventoryRequest.current;
    const before = downloadRevision.current;
    try {
      const data = await backend_call('models.list');
      if (request !== inventoryRequest.current) return;
      setInventory(data);
      if (downloadingDraft?.base !== JSON.stringify(data.settings)) downloadingDraft = undefined;
      setDraft(current => current ?? downloadingDraft?.selection ?? modelDraft(data));
      if (downloadRevision.current === before) setDownload(data.download);
    } catch (failure) {
      if (request === inventoryRequest.current) setError(errorMessage(failure));
    } finally {
      if (request === inventoryRequest.current) setLoading(false);
    }
  }

  useEffect(() => {
    if (!connected) {
      setLoading(false);
      setOperation(null);
      pending.current = null;
      return;
    }
    setLoading(true);
    setError('');
    setDraft(null);
    const stopDownload = subscribeEvent('models.download', value => {
      downloadRevision.current++;
      setDownload(value);
      if (['completed', 'failed', 'cancelled'].includes(value.state)) void refresh();
    });
    const stopConfigured = subscribeEvent('models.configured', ({ device }) => {
      if (pending.current === 'save' || pending.current === 'download') return;
      setDraft(current => current && { ...current, device });
      void refresh();
    });
    void refresh();
    return () => { connection.current++; inventoryRequest.current++; stopDownload(); stopConfigured(); };
  }, [connected]);

  function edit(values: Partial<ModelPreferences>) {
    setDraft(current => current && { ...current, ...values });
  }

  async function perform(action: NonNullable<typeof operation>, picker?: 'directory' | 'model_file') {
    if (pending.current || (action === 'cancel' ? !connected || !downloading : !editable || !draft)) return;
    const before = connection.current;
    pending.current = action;
    setOperation(action);
    setError('');
    try {
      if (action === 'cancel') {
        if (download?.target !== 'recognition' || download.generation === undefined) {
          throw new Error('无法确认当前下载任务，请重新打开模型管理。');
        }
        if (!await backend_call('models.cancel', { target: download.target, generation: download.generation })) {
          await refresh();
        }
      } else if (action === 'pick' && picker) {
        const path = await (picker === 'directory' ? pick_folder() : pick_model_file());
        if (before === connection.current && path !== null) edit({ [picker]: path });
      } else if (draft) {
        inventoryRequest.current++;
        const selection = {
          selected_model: draft.selected_model, device: draft.device, source: draft.source,
          directory: draft.directory?.trim() || null, model_file: native ? draft.model_file?.trim() || null : null,
        };
        if (action === 'save') {
          const saved = await backend_call('models.configure', { ...selection, require_ready: true });
          downloadingDraft = undefined;
          if (before !== connection.current) return;
          setInventory(saved);
          setDraft(modelDraft(saved));
          onClose();
        } else {
          const started = downloadRevision.current;
          const result = await backend_call('models.download', selection);
          if (inventory) downloadingDraft = { base: JSON.stringify(inventory.settings), selection };
          if (before === connection.current && started === downloadRevision.current) setDownload(result);
        }
      }
    } catch (failure) {
      if (before === connection.current) setError(errorMessage(failure));
    } finally {
      if (before === connection.current) { pending.current = null; setOperation(null); }
    }
  }

  const closingDisabled = operation === 'save' || operation === 'download' || operation === 'pick';
  function close() {
    if (!closingDisabled) onClose();
  }

  return <Modal title="模型管理" className="ft-settings-model-modal" busy={closingDisabled} backdropClose={false} onClose={close}
    footer={<>
      {downloading && download && <DownloadProgress download={download} />}
      <button type="button" className="ui-button accent" disabled={!editable} onClick={() => void perform('save')}>保存并使用</button>
      <button type="button" className="ui-button" data-modal-close disabled={closingDisabled} onClick={close}>关闭</button>
    </>}>
    <div className="ft-settings-modal-body">
      {loading && <p className="ft-settings-help" role="status"><span className="spinner" />正在读取模型…</p>}
      {inventory && draft && <>
        <fieldset className="ft-settings-fields" disabled={!editable}>
          <label className="ft-settings-field">识别模型
            <select className="ui-select" value={draft.selected_model} onChange={event => edit({ selected_model: event.currentTarget.value })}>
              {inventory.assets.filter(asset => asset.kind === 'asr').map(asset =>
                <option key={asset.id} value={asset.id}>{asset.name} · {asset.ready ? '已下载' : '未下载'}</option>)}
            </select>
          </label>
          <label className="ft-settings-field">推理设备
            <select className="ui-select" value={draft.device} onChange={event => edit({ device: event.currentTarget.value })}>
              <option value="vulkan">GPU · Vulkan 加速</option><option value="cpu">CPU · 处理器推理</option>
              {draft.device !== 'vulkan' && draft.device !== 'cpu' && <option value={draft.device}>GPU · {draft.device}</option>}
              {inventory.settings.device !== draft.device && inventory.settings.device.startsWith('Vulkan') &&
                <option value={inventory.settings.device}>GPU · {inventory.settings.device}</option>}
            </select>
          </label>
          <p className="ft-settings-help">CPU 和 GPU 使用同一份模型文件。保存后会释放当前模型，下次转写使用所选设备。GPU 不可用时会提示错误。</p>
          <label className="ft-settings-field">下载源
            <select className="ui-select" value={draft.source} onChange={event => edit({ source: event.currentTarget.value })}>
              {sourcesFor(inventory).map(source => <option key={source} value={source}>{source === 'modelscope' ? 'ModelScope' : 'Hugging Face'}</option>)}
            </select>
          </label>
          <div className="ft-settings-field-row">
            <label className="ft-settings-field">模型存放目录
              <input className="ui-input" placeholder={inventory.settings.directory ? "留空恢复默认目录" : inventory.directory} value={draft.directory ?? ''} onChange={event => edit({ directory: event.currentTarget.value })} />
            </label>
            <IconButton label="选择模型文件夹" glyph="&#xED25;" onClick={() => void perform('pick', 'directory')} />
          </div>
          {native && <div className="ft-settings-field-row">
            <label className="ft-settings-field">已有 GGUF 文件（留空则从模型目录查找）
              <input className="ui-input" value={draft.model_file ?? ''} onChange={event => edit({ model_file: event.currentTarget.value })} />
            </label>
            <IconButton label="选择 GGUF 文件" glyph="&#xE8E5;" onClick={() => void perform('pick', 'model_file')} />
          </div>}
        </fieldset>
        <p className="ft-settings-help">{native
          ? '请使用兼容 CrispASR 的 Q8 GGUF 模型。原有 safetensors 文件会保留，已有的分段模型可继续使用。'
          : '可直接选择已有的 models 文件夹。下载源仅适用于 Qwen，分段模型使用固定版本。'}</p>
        {(draft.directory || '') !== (inventory.settings.directory || '') || (draft.model_file || '') !== (inventory.settings.model_file || '')
          ? <p className="ft-settings-help">下方显示当前配置的文件。保存并使用时会检查新位置。</p> : null}
        <ul className="ft-settings-assets">{inventory.assets.map(asset =>
          <li key={asset.id}>{asset.ready ? '✓ ' : '○ '}{asset.name} · {asset.ready ? '已下载' : '未下载'}</li>)}</ul>
        <div className="ft-settings-inline">
          <button type="button" className="ui-button" title="仅下载所选模型和分段模型，不更改当前配置" disabled={!editable} onClick={() => void perform('download')}>
            <i className="ui-glyph" aria-hidden="true">&#xE896;</i>下载模型
          </button>
          <button type="button" className="ui-button" title="取消下载"
            disabled={!connected || !downloading || download?.target !== 'recognition' || download.generation === undefined || operation !== null}
            onClick={() => void perform('cancel')}>
            <i className="ui-glyph" aria-hidden="true">&#xE711;</i>取消下载
          </button>
        </div>
        {!downloading && <p className="ft-settings-help" role="status">{status}</p>}
      </>}
      {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    </div>
  </Modal>;
}
