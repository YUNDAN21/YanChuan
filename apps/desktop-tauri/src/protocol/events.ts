import type {
  AudioSourceState, CaptionEntry, ChatActivityUpdate, ChatConversation, ChatPreview, Configuration,
  DeletedMeeting, Hello, MeetingData, MeetingMetadata, MeetingRecordingInfo, ModelDownload, Snapshot,
  SummaryEntry, Theme, TranscriptEntry, TranslationResult, TranslationUnit,
} from './types';

export interface BackendPayloads {
  state: Pick<Snapshot, 'state' | 'mode' | 'active'>;
  'session.source': AudioSourceState;
  'meeting.loaded': MeetingData;
  'meeting.recording': MeetingRecordingInfo;
  'meeting.renamed': MeetingMetadata;
  'meeting.deleted': DeletedMeeting;
  'chat.updated': ChatConversation;
  'chat.activity': ChatActivityUpdate;
  'chat.preview': ChatPreview;
  transcript: TranscriptEntry;
  captions: { confirmed: CaptionEntry[]; pending: CaptionEntry | null };
  'captions.reset': null;
  'translation.units': { units: TranslationUnit[]; removed: string[] };
  translation: TranslationResult;
  'translation.reset': null;
  'translation.status': string;
  'summary.summary': SummaryEntry;
  'summary.busy': boolean;
  'summary.error': string;
  'summary.export': string;
  error: string;
  configuration: Configuration;
  appearance: Theme;
  progress: { stage: string; state: string; seconds: number };
  'file.progress': { processed_seconds: number; chunks_completed: number };
  finished: null;
  'models.configured': { device: string };
  'models.download': ModelDownload;
  'notes.changed': { action: string };
}

export type BackendEventName = keyof BackendPayloads;
export interface BackendEvent<K extends BackendEventName> {
  type: 'event';
  seq: number;
  session_id?: string | null;
  name: K;
  payload: BackendPayloads[K];
}

export type ConnectedEvent = { seq: number; type: 'connected'; hello: Hello };
export type DisconnectedEvent = { seq: number; type: 'disconnected'; message: string };
export type BackendEventEnvelope = {
  [K in BackendEventName]: { seq: number; type: 'event'; name: K; data: BackendEvent<K> }
}[BackendEventName] | ConnectedEvent | DisconnectedEvent;

export interface BackendSubscription {
  hello: Hello | null;
  connected: boolean;
  events: BackendEventEnvelope[];
}
