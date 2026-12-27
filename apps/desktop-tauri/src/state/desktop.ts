import { readRecordingPreferences, saveRecordingPreferences } from './recordingPreferences';
import { listen } from '../bridge';
import { applyEvent, initial, loadChat, loadHello, loadMeeting, mergeSnapshot, type DesktopSnapshot } from '../model';
import { backend_call, backend_connect, backend_subscribe, startup_stage } from '../protocol/client';
import type { BackendEventEnvelope } from '../protocol/events';
import type { AudioSource, MeetingItem, Theme } from '../protocol/types';
import { publishEvent } from './events';

export interface DesktopClient {
  listen: typeof listen;
  backend_call: typeof backend_call;
  backend_connect: typeof backend_connect;
  backend_subscribe: typeof backend_subscribe;
  startup_stage?: typeof startup_stage;
}

export class DesktopState {
  value: DesktopSnapshot;
  private observers = new Set<() => void>();
  private stop?: () => void;
  private disposed = false;
  private subscribing = true;
  private connecting = false;
  private listRevision = 0;
  private connectionRevision = 0;
  private openRevision = 0;
  private snapshotRevision = 0;
  private deviceRevision = 0;
  private firstCaptionRecorded = false;
  private started?: Promise<void>;
  constructor(theme: Theme, private client: DesktopClient = { listen, backend_call, backend_connect, backend_subscribe, startup_stage }) {
    const { microphone_id, system_id } = readRecordingPreferences();
    this.value = { ...initial, selectedDevices: { microphone_id, system_id }, configuration: { ...initial.configuration, appearance: theme } };
  }
  subscribe = (notify: () => void) => { this.observers.add(notify); return () => { this.observers.delete(notify); }; };
  snapshot = () => this.value;
  update(value: DesktopSnapshot) {
    if (this.disposed) return;
    if (value.meeting?.metadata.id !== this.value.meeting?.metadata.id || value.connected !== this.value.connected) {
      this.snapshotRevision++;
      this.chatRevision++;
      this.chatRequest = this.loadedChat = undefined;
    }
    this.value = value;
    this.observers.forEach(notify => notify());
  }
  patch(value: Partial<DesktopSnapshot>) { this.update({ ...this.value, ...value }); }
  fail = (error: unknown) => { const message = error instanceof Error ? error.message : String(error); if (this.value.error !== message) this.patch({ error: message }); };
  clearError = () => this.patch({ error: '' });
  setSummaryState = (text: string) => this.patch({ summary_state: text });
  async refreshMeetings() {
    const revision = ++this.listRevision;
    const connection = this.connectionRevision;
    const current = () => revision === this.listRevision && connection === this.connectionRevision;
    try {
      const meetings = await this.client.backend_call('meetings.list');
      if (current()) this.patch({ meetings, meetingsReady: true, meetingsError: false });
    } catch {
      // Retain the last successful list and current selection. An unreadable
      // directory must not look like a successful first run with no history.
      if (current()) this.patch({ meetingsReady: false, meetingsError: true });
    }
  }
  private chatRequest?: Promise<void>;
  private loadedChat?: Promise<void>;
  refreshChat() {
    if (this.chatRequest) return this.chatRequest;
    const task = this.fetchChat().finally(() => { if (this.chatRequest === task) this.chatRequest = undefined; });
    return this.chatRequest = task;
  }
  private chatRevision = 0;
  private async fetchChat() {
    const revision = this.chatRevision;
    const id = this.value.meeting?.metadata.id;
    if (!id) return;
    const connection = this.connectionRevision;
    const chat = await this.client.backend_call('chat.list');
    if (revision === this.chatRevision && connection === this.connectionRevision && this.value.meeting?.metadata.id === id) this.update(loadChat(this.value, chat));
  }
  private async refreshSnapshot(summarySequence?: number) {
    const revision = ++this.snapshotRevision;
    const id = this.value.meeting?.metadata.id;
    const connection = this.connectionRevision;
    const snapshot = await this.client.backend_call('snapshot');
    if (revision !== this.snapshotRevision || connection !== this.connectionRevision || id !== this.value.meeting?.metadata.id || snapshot.meeting?.metadata.id !== id) return;
    if (snapshot.sequence < (summarySequence ?? this.value.backendSequence)) return;
    if (summarySequence !== undefined) {
      const meeting = this.value.meeting;
      if (meeting && snapshot.meeting && snapshot.meeting.metadata.summary_cursor >= meeting.metadata.summary_cursor && snapshot.meeting.summaries.length >= meeting.summaries.length) {
        this.patch({
          meeting: {
            ...meeting, summaries: snapshot.meeting.summaries,
            metadata: { ...meeting.metadata, summary_cursor: snapshot.meeting.metadata.summary_cursor },
          },
        });
      }
      return;
    }
    this.update(mergeSnapshot(this.value, snapshot));
  }
  private receive = (event: BackendEventEnvelope) => {
    const old = this.value;
    if (this.disposed || event.seq <= old.sequence) return;
    if (event.type === 'connected' || event.type === 'disconnected') this.connectionRevision++;
    this.update(applyEvent(old, event));
    publishEvent(event);
    if (event.type === 'connected') {
      if (!this.subscribing && !this.connecting) void this.refreshConnected().catch(this.fail);
    }
    if (event.type !== 'event' || event.data.seq <= old.backendSequence) return;
    const { session_id: session } = event.data;
    if (!this.firstCaptionRecorded && (session === undefined || session === old.session_id)) {
      const hasText = event.name === 'transcript' ? !!event.data.payload.text.trim()
        : event.name === 'captions' && (event.data.payload.confirmed.some(item => !!item.text.trim()) || !!event.data.payload.pending?.text.trim());
      if (hasText) {
        this.firstCaptionRecorded = true;
        void this.client.startup_stage?.({ name: 'first_caption' }).catch(() => {});
      }
    }
    if (event.name === 'captions.reset') this.openRevision++;
    if (event.name === 'meeting.loaded') this.loadedChat = this.refreshChat().catch(this.fail);
    const exportRecovered = event.name === 'summary.export' && !event.data.payload && old.meeting?.export_error;
    if (exportRecovered || ['meeting.loaded', 'meeting.resegmented', 'meeting.deleted', 'meeting.renamed', 'finished'].includes(event.name) ||
      event.name === 'state' && old.state !== 'recording' && this.value.state === 'recording' && this.value.mode !== 'captions') void this.refreshMeetings();
    if (event.name === 'summary.summary') {
      const p = event.data.payload;
      const meeting = this.value.meeting;
      if (meeting && (!p.meeting_id || p.meeting_id === meeting.metadata.id && (meeting.summaries[meeting.summaries.length - 1]?.id ?? 0) < p.id)) {
        void this.refreshSnapshot(event.data.seq).catch(this.fail);
      }
    }
    else if (['transcript', 'state', 'session.source'].includes(event.name) && session === undefined) {
      void this.refreshSnapshot().catch(this.fail);
    }
  };
  start() { return this.started ??= this.initialize(); }
  private async initialize() {
    let buffering = true;
    const buffered: BackendEventEnvelope[] = [];
    this.stop = await this.client.listen<BackendEventEnvelope>('backend-event', event => buffering ? buffered.push(event) : this.receive(event));
    if (this.disposed) { this.stop(); return; }
    try {
      const subscription = await this.client.backend_subscribe();
      if (this.disposed) return;
      if (subscription.hello) this.update(loadHello(this.value, subscription.hello));
      this.patch({ connected: subscription.connected });
      buffered.push(...subscription.events);
      buffered.sort((a, b) => a.seq - b.seq).forEach(this.receive);
      buffering = false;
      this.subscribing = false;
      if (!this.value.connected && !subscription.hello) await this.connect(false);
      else if (this.value.connected) await this.refreshConnected();
    } finally { buffering = false; }
  }
  private async refreshConnected() {
    const connection = this.connectionRevision;
    await this.refreshMeetings();
    // Only enumerate at startup when a saved device needs to be checked.
    const selected = this.value.selectedDevices;
    if (selected.system_id || selected.microphone_id) await this.refreshDevices();
    if (this.value.meeting) await this.refreshChat();
    if (connection === this.connectionRevision && this.value.connected) this.patch({ connectionReady: true });
  }
  async connect(reconnect = true) {
    if (this.connecting) return;
    const connection = ++this.connectionRevision;
    this.patch({ status: '正在连接本地服务…', error: '', connectionReady: false });
    this.connecting = true;
    try {
      const hello = await this.client.backend_connect({ reconnect });
      // A connected event may already have applied a newer snapshot.
      if (connection === this.connectionRevision) this.update(loadHello(this.value, hello));
      await this.refreshConnected();
    } finally { this.connecting = false; }
  }
  async open(item: Pick<MeetingItem, 'directory'>) {
    const revision = ++this.openRevision;
    if (this.value.meeting?.directory.toLowerCase() === item.directory.toLowerCase()) return true;
    if (this.value.active) throw new Error('录音进行中，结束后再切换会议');
    const connection = this.connectionRevision;
    const current = () => revision === this.openRevision && connection === this.connectionRevision && !this.disposed;
    const data = await this.client.backend_call('meetings.open', { directory: item.directory, event_only: true });
    if (!current()) return false;
    const loaded = () => this.value.meeting?.metadata.id === data.metadata.id && this.value.meeting.directory === data.directory;
    if (!loaded() && !('entries' in data)) {
      // The bridge may deliver the acknowledgement before the event.
      await new Promise<void>(resolve => {
        const done = () => { clearTimeout(timer); unsubscribe(); resolve(); };
        const timer = setTimeout(done, 350);
        const unsubscribe = this.subscribe(() => { if (!current() || loaded()) done(); });
      });
      if (!current()) return false;
      if (!loaded()) {
        const snapshot = await this.client.backend_call('snapshot');
        if (!current() || snapshot.sequence < this.value.backendSequence || snapshot.meeting?.metadata.id !== data.metadata.id) return false;
        this.update(mergeSnapshot(loadMeeting(this.value, snapshot.meeting), snapshot));
        this.loadedChat = this.refreshChat();
      }
    } else if (!loaded() && 'entries' in data) {
      this.update(loadMeeting(this.value, data));
      this.loadedChat = this.refreshChat();
    }
    await this.loadedChat;
    return current() && this.value.meeting?.directory.toLowerCase() === item.directory.toLowerCase();
  }
  async rename(title: string, meeting_id = this.value.meeting?.metadata.id) {
    if (!meeting_id) throw new Error('请先打开会议');
    await this.client.backend_call('meetings.rename', { title, meeting_id });
    await this.refreshMeetings();
  }
  async delete(item: Pick<MeetingItem, 'directory'>) {
    if (this.value.active) throw new Error('请先结束录音，再删除会议。');
    const deleted = await this.client.backend_call('meetings.delete', { directory: item.directory });
    if (this.value.meeting?.metadata.id === deleted.id) this.update(loadMeeting(this.value, null));
    await this.refreshMeetings();
  }
  async setSource(source: AudioSource) {
    if (this.value.sourceSending || this.value.audio_source.switching || source === this.value.audio_source.source) return;
    this.patch({ sourceSending: true, error: '' });
    try { await this.client.backend_call('session.source', { source, session_id: this.value.session_id }); }
    finally { this.patch({ sourceSending: false }); }
  }
  selectDevice(kind: 'microphone' | 'system', id: string | null) {
    const selectedDevices = { ...this.value.selectedDevices, [kind + '_id']: id };
    saveRecordingPreferences(selectedDevices);
    this.patch({ selectedDevices });
  }
  refreshDevices = async () => {
    if (!this.value.connected || this.disposed) return;
    const connection = this.connectionRevision;
    const revision = ++this.deviceRevision;
    const current = () => !this.disposed && this.value.connected &&
      connection === this.connectionRevision && revision === this.deviceRevision;
    try {
      const devices = await this.client.backend_call('devices.list');
      if (!current()) return;
      const { microphone_id, system_id } = this.value.selectedDevices;
      const selectedDevices = {
        microphone_id: devices.some(item => item.kind === 'microphone' && item.id === microphone_id) ? microphone_id : null,
        system_id: devices.some(item => item.kind === 'system' && item.id === system_id) ? system_id : null,
      };
      const lost = [microphone_id && !selectedDevices.microphone_id && '麦克风',
        system_id && !selectedDevices.system_id && '系统声音设备'].filter(Boolean);
      this.patch({ devices, selectedDevices, ...(lost.length ? {
        captureWarnings: [ ...new Set([...(this.value.captureWarnings ?? []),
          '上次选择的' + lost.join('和') + '不可用，已改用系统默认设备。']) ],
      } : {}) });
    } catch (error) {
      if (current()) this.fail(error);
    }
  };
  dispose() { this.disposed = true; this.stop?.(); }
}
