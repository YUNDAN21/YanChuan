import { isTauri } from '../bridge';

const channelName = 'yanchuan-caption-close';

export function listenForCaptionClose(close: () => void) {
  if (!isTauri) return;
  const channel = new BroadcastChannel(channelName);
  channel.onmessage = event => { if (event.data === null) close(); };
  return () => channel.close();
}

export function requestCaptionClose() {
  if (!isTauri) { window.close(); return; }
  const channel = new BroadcastChannel(channelName);
  channel.postMessage(null);
  channel.close();
}
