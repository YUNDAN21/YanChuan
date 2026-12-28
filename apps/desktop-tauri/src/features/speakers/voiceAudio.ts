import type { VoiceExcerpt } from '../../protocol/types';

export const rate = 16000;
export const maxRecordingSeconds = 30;

export function splitAudio(samples: Int16Array): VoiceExcerpt[] {
  if (samples.length < rate * 6) throw new Error('录音太短，请选用至少 6 秒的单人录音。');
  const count = Math.max(2, Math.ceil(samples.length / (5 * rate)));
  return Array.from({ length: count }, (_, id) => {
    const start = Math.floor(samples.length * id / count);
    const length = Math.floor(samples.length * (id + 1) / count) - start;
    return { id, start, length, text: '', track: 'mix', speaker: '', assigned: '' };
  });
}

export async function decodeAudio(blob: Blob) {
  if (blob.size > 32 * 1024 * 1024) throw new Error('请选用 32 MB 以内的录音。');
  if (!blob.size) throw new Error('录音中没有音频，请重新选择或录制。');
  const context = new OfflineAudioContext(1, 1, rate);
  const buffer = await context.decodeAudioData(await blob.arrayBuffer()).catch(() => {
    throw new Error('无法读取这段录音，请尝试 WAV 或 MP3 格式。');
  });
  const pcm = new Int16Array(buffer.length);
  const channels = Array.from({ length: buffer.numberOfChannels }, (_, c) => buffer.getChannelData(c));
  for (let i = 0; i < pcm.length; i++) {
    let sample = 0;
    for (const channel of channels) sample += channel[i];
    pcm[i] = Math.min(32767, Math.max(-32768, Math.round(sample * 32768 / channels.length)));
  }
  return { pcm, clips: splitAudio(pcm) };
}

export async function captureMicrophone(
  signal: AbortSignal, tick: (seconds: number) => void, onStart: (stop: () => void) => void,
): Promise<Blob> {
  if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) {
    throw new Error('当前环境不支持麦克风录制，请改用「导入录音」。');
  }
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true }).catch((error: DOMException) => {
    throw new Error(error.name === 'NotAllowedError'
      ? '无法访问麦克风，请在 Windows 和应用中允许使用麦克风。'
      : '无法连接麦克风，请检查默认输入设备是否可用。');
  });
  let timer: number | undefined;
  let finish = () => {};
  try {
    signal.throwIfAborted();
    const recorder = new MediaRecorder(stream);
    const pieces: Blob[] = [];
    finish = () => {
      if (recorder.state !== 'inactive') recorder.stop();
      stream.getTracks().forEach(track => track.stop());
    };
    signal.addEventListener('abort', finish, { once: true });
    document.addEventListener('visibilitychange', finish);
    return await new Promise<Blob>((resolve, reject) => {
      recorder.ondataavailable = e => { if (e.data.size) pieces.push(e.data); };
      recorder.onstop = () => resolve(new Blob(pieces, { type: recorder.mimeType }));
      recorder.onerror = () => reject(new Error('录制中断，请检查麦克风后重试。'));
      recorder.start();
      const start = performance.now();
      onStart(finish);
      timer = window.setInterval(() => {
        const seconds = Math.floor((performance.now() - start) / 1000);
        tick(seconds);
        if (seconds >= maxRecordingSeconds) finish();
      }, 200);
    });
  } finally {
    signal.removeEventListener('abort', finish);
    document.removeEventListener('visibilitychange', finish);
    window.clearInterval(timer);
    stream.getTracks().forEach(track => { if (track.readyState !== 'ended') track.stop(); });
  }
}
