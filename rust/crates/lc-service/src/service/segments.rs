use super::*;
use lc_meetings::store::{SegmentEdit, TranscriptEntry};

impl DesktopService {
    pub(super) fn segments(
        &self,
        meeting_id: &str,
        entry: Option<i64>,
        edit: Option<SegmentEdit>,
    ) -> Result<Value> {
        let shared = &self.shared;
        let commands = shared.commands.lock();
        self.check_meeting_id(meeting_id)?;
        let store = shared.meeting_store()?;
        let Some(edit) = edit else {
            let mut info = json!(store.segment_info()?);
            if let Some(id) = entry {
                let row = shared
                    .state
                    .lock()
                    .meeting
                    .as_ref()
                    .and_then(|m| m.data.entries.iter().find(|e| e.id == id))
                    .cloned()
                    .ok_or_else(|| ServiceError::request_failed("请重新选择发言。"))?;
                drop(commands);
                // Only return a short, low-resolution envelope. Missing or unsupported
                // recordings still allow editing with a text-based estimate.
                info["energy"] = json!(self.segment_energy(meeting_id, &row).unwrap_or_default());
            }
            return Ok(info);
        };
        {
            let state = shared.state.lock();
            if state.closing || state.session.is_some() || state.summary_busy {
                return Err(ServiceError::request_failed(
                    "请在转写和总结完成后调整分段。",
                ));
            }
        }
        if shared.voices.lock().active_directory().is_some() {
            return Err(ServiceError::request_failed(
                "请在发言人识别完成后调整分段。",
            ));
        }
        let _lease = shared.analysis_lease(store.directory())?;
        let mut vault = vault::Vault::load(&shared.data)?;
        store.edit_segments_with(edit, |db, ids| {
            if vault.revoke(meeting_id, ids.iter().copied()) {
                vault.coupled_save(db, &shared.data, true)?;
            }
            Ok(())
        })?;
        shared.stop_voices(true);
        let (metadata, entries, summaries) = store.read_for_open()?;
        let speakers = store.speakers()?;
        let edits = store.edit_states()?;
        let error = shared.redact(&store.export_error());
        {
            let mut state = shared.state.lock();
            let data = &mut state.meeting.as_mut().expect("current meeting").data;
            data.metadata = metadata;
            data.entries = entries;
            data.summaries = summaries;
            data.speakers = speakers;
            data.edits = edits;
            data.export_error = error;
            let updated = payload(&*data);
            shared.emit_locked(&mut state, "meeting.resegmented", updated);
        }
        shared.publish_export(store.directory(), store.export_error(), true);
        Ok(json!(store.segment_info()?))
    }

    fn segment_energy(&self, id: &str, row: &TranscriptEntry) -> Option<Vec<u32>> {
        let duration = row.end_seconds - row.start_seconds;
        if !(0.1..=90.).contains(&duration) || row.start_seconds < 0. {
            return None;
        }
        let track = if row.source_key.starts_with("live:mic:") {
            "microphone"
        } else if row.source_key.starts_with("live:system:") {
            "system"
        } else {
            "mix"
        };
        let read = |offset, length| {
            let mut response = self.recording_track(id, offset, length, track).ok()?;
            if response["mime"] != "audio/wav" {
                return None;
            }
            serde_json::from_value::<Vec<u8>>(response["bytes"].take()).ok()
        };
        let header = read(0, 44)?;
        if header.len() != 44
            || &header[..4] != b"RIFF"
            || &header[8..16] != b"WAVEfmt "
            || &header[20..24] != [1, 0, 1, 0]
            || header[24..28] != 16000u32.to_le_bytes()
            || &header[34..36] != [16, 0]
            || &header[36..40] != b"data"
        {
            return None;
        }
        let mut offset = 44 + (row.start_seconds * 16000.).round() as u64 * 2;
        let mut frames = (duration * 50.).floor() as u64;
        let mut result = Vec::with_capacity(frames as usize);
        while frames > 0 {
            let count = frames.min(200);
            let bytes = read(offset, count * 640)?;
            for frame in bytes.chunks_exact(640) {
                let sum: u64 = frame
                    .chunks_exact(2)
                    .map(|p| i16::from_le_bytes([p[0], p[1]]) as i64)
                    .map(|x| (x * x) as u64)
                    .sum();
                result.push((sum / 320) as u32);
            }
            if bytes.len() as u64 != count * 640 {
                break;
            }
            frames -= count;
            offset += count * 640;
        }
        Some(result)
    }
}
