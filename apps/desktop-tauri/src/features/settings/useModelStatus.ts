import { useCallback, useEffect, useRef, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { ModelDownload, ModelInventory } from '../../protocol/types';
import { subscribeEvent } from '../../state/events';

export function incompleteModels(inventory: ModelInventory) {
  const { settings, assets } = inventory;
  return !assets.some(a => a.kind === 'asr' && a.id === settings.selected_model && a.ready)
    || assets.some(a => a.kind === 'segmentation' && !a.ready);
}

// The toolbar outlives the settings dialog. Do not replace an event with an older list response.
export function useModelStatus(connected: boolean) {
  const [download, setDownload] = useState<ModelDownload>();
  const [missing, setMissing] = useState(false);
  const revision = useRef(0);
  const refresh = useCallback(async () => {
    if (!connected) return;
    const check = ++revision.current;
    try {
      const inventory = await backend_call('models.list');
      if (check !== revision.current || !inventory?.assets) return;
      setMissing(incompleteModels(inventory));
      setDownload(inventory.download);
    } catch {
      // Older services can still start a session. The backend enforces readiness.
    }
  }, [connected]);
  useEffect(() => {
    if (!connected) { setDownload(undefined); setMissing(false); return; }
    const stop = subscribeEvent('models.download', value => {
      revision.current++;
      setDownload(value);
      if (value.state !== 'downloading') void refresh();
    });
    const configured = subscribeEvent('models.configured', () => void refresh());
    void refresh();
    return () => { revision.current++; stop(); configured(); };
  }, [connected, refresh]);
  return { download, missing, refresh };
}
