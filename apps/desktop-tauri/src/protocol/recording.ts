export const OPUS_TRACK_KBPS = [64, 32, 24, 16] as const;
export type RecordingKbps = 0 | typeof OPUS_TRACK_KBPS[number];

export function recordingBytesPerHour(kbps: RecordingKbps) {
  // Two independent tracks. WAV includes the 44-byte PCM header.
  return kbps === 0 ? 16_000 * 4 * 3600 + 44 : kbps * 2 * 1000 * 3600 / 8;
}
