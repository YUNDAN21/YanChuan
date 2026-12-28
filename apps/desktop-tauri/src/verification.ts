import { afterPaint } from './bridge';
import { app_exit, backend_call as call, captions_open, captions_presentation, startup_stage, verification_clipboard, verification_report } from './protocol/client';
import type { CaptionPresentation } from './protocol/types';
import type { DesktopSnapshot } from './model';
import { DesktopState } from './state/desktop';

function waitState(state: DesktopState, check: (value: DesktopSnapshot) => boolean, milliseconds: number, label: string) {
  return new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => done(new Error(label + '超时')), milliseconds);
    const stop = state.subscribe(inspect);
    function done(error?: Error) { clearTimeout(timer); stop(); error ? reject(error) : resolve(); }
    function inspect() {
      if (check(state.value)) done();
      else if (!state.value.connected || state.value.state === 'error') done(new Error(state.value.error || '转写失败'));
    }
    inspect();
  });
}
export async function waitCaption(check: (value: CaptionPresentation) => boolean, milliseconds = 30000) {
  const deadline = performance.now() + milliseconds;
  while (performance.now() < deadline) {
    const value = await captions_presentation();
    if (value.ready && check(value)) return value;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error('字幕窗呈现回执超时');
}
export async function verifyPcm(state: DesktopState, file: string) {
  const started = performance.now(), stages: Record<string, number> = {};
  const mark = (name: string) => { stages[name] ??= (performance.now() - started) / 1000; };
  const report: Record<string, unknown> = { success: false, mode: 'pcm', timing_origin: 'verification_started', silent: true, stages };
  let session: string | undefined;
  let stopObserve: (() => void) | undefined;
  let step = '打开并连接字幕窗';
  try {
    await captions_open();
    await waitCaption(value => value.connected);
    mark('captions_opened');
    step = '开始文件转写';
    stopObserve = state.subscribe(() => {
      const current = state.value;
      if (session && current.session_id !== session) return;
      if (current.captions.length || current.pending?.text) mark('first_caption');
      if (session && current.finishedSession === session) mark('finished');
    });
    const result = await call('session.start', { mode: 'file', title: 'Tauri 无声功能验证', file,
      selection: { source: 'system', language: 'zh', microphone_id: null, system_id: null } });
    session = result.session_id;
    report.session_id = session; mark('session_started');
    step = '等待首次字幕';
    await waitState(state, value => value.session_id === session && (value.captions.length > 0 || !!value.pending?.text), 480000, '首次字幕');
    mark('first_caption');
    step = '等待文件转写结束';
    await waitState(state, value => value.finishedSession === session && !value.active, 480000, '文件转写结束');
    mark('finished');
    const finished = await call('snapshot');
    if (finished.mode !== 'file' || finished.session_id !== session || finished.state !== 'ended' || finished.active) {
      throw new Error('后台未确认本次会话以文件模式结束');
    }
    report.backend_session_mode = finished.mode;
    step = '核对已保存转写';
    await call('session.stop', { session_id: session }); mark('stopped');
    const snapshot = await call('snapshot');
    if (snapshot.state !== 'ended' || !snapshot.meeting?.entries.length) throw new Error('真实文件没有保存转写结果');
    const meeting = snapshot.meeting;
    const text = meeting.entries.map(entry => entry.text).join('\n');
    report.text = text; report.entries = meeting.entries.length; report.meeting_directory = meeting.directory;
    step = '核对字幕窗呈现';
    const caption = await waitCaption(value => value.session_id === session && !value.active && value.caption_count > 0 && value.rows?.some((row: string) => row.trim()));
    if (!caption.rows.some((row: string) => snapshot.captions.some(entry => entry.text.includes(row)))) throw new Error('字幕窗未呈现真实识别原文');
    mark('captions_rendered');
    report.caption_presentation = caption;
    step = '核对历史重开';
    await call('meetings.open', { directory: meeting.directory });
    const reopened = await call('snapshot');
    if (reopened.meeting?.metadata.id !== meeting.metadata.id || JSON.stringify(reopened.meeting.entries) !== JSON.stringify(meeting.entries)) throw new Error('历史重开校验失败');
    report.history_reopened = true; mark('history_reopened');
    step = '核对主窗口原文';
    await afterPaint();
    const displayed = Array.from(document.querySelectorAll('.transcript p')).map(node => node.textContent).join('\n');
    if (displayed !== text) throw new Error('主窗口呈现与已保存转写不一致');
    step = '核对剪贴板';
    const clipboardSkipped = await verification_clipboard({ text: displayed });
    report.clipboard_verified = clipboardSkipped === null;
    if (clipboardSkipped !== null) report.clipboard_skipped = clipboardSkipped;
    mark('presentation_verified');
    report.success = true;
  } catch (error) { report.error = step + '失败'; state.fail(error); }
  finally {
    stopObserve?.();
    try { if (session && state.value.active) await call('session.stop', { session_id: session }); }
    catch (error) { report.success = false; report.stop_error = '无法停止文件转写'; state.fail(error); }
    mark('total');
    await verification_report({ value: report });
    await app_exit();
  }
}
export async function openScene(state: DesktopState, scene: 'meeting' | 'captions') {
  const latest = [...state.value.meetings].sort((a, b) => String(b.started_at).localeCompare(String(a.started_at)))[0];
  if (latest) await state.open(latest);
  if (state.value.meeting?.summaries.length) await import('./Markdown');
  await afterPaint();
  if (scene === 'captions') {
    const current = state.value;
    if (!current.captions.length && current.meeting?.entries.length) {
      state.patch({ captions: current.meeting.entries.map(entry => ({ ...entry, key: String(entry.id), pending: false })), pending: null, active: false });
      await afterPaint();
    }
    await captions_open();
    await waitCaption(value => !value.active && value.connected && value.caption_count === state.value.captions.length);
  }
  await afterPaint();
  await startup_stage({ name: 'scene_ready' });
  await verification_report({ value: { success: true, mode: 'scene', scene, meeting_id: state.value.meeting?.metadata.id ?? null, entries: state.value.meeting?.entries.length ?? 0, captions: state.value.captions.length, silent: true } });
}
