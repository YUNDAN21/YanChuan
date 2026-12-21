use std::io;
use std::sync::Arc;

use lc_asr_core::Result;

use crate::spool::pcm_bytes;
use crate::{AudioSink, Backlog};

pub trait RecordingReceiver: Send + Sync {
    fn append_pcm(&self, pcm: &[u8]) -> io::Result<()>;
    fn finish(&self) -> io::Result<()>;
}

pub struct RecordingBacklog {
    backlog: Arc<dyn Backlog>,
    recording: Arc<dyn RecordingReceiver>,
}

impl RecordingBacklog {
    pub fn new(backlog: Arc<dyn Backlog>, recording: Arc<dyn RecordingReceiver>) -> Self {
        Self { backlog, recording }
    }
}

impl AudioSink for RecordingBacklog {
    fn duration(&self) -> f64 {
        self.backlog.duration()
    }

    fn append(&self, samples: &[f32]) -> io::Result<()> {
        self.backlog.append(samples)?;
        self.recording.append_pcm(&pcm_bytes(samples))
    }

    fn samples(&self, start: f64, end: f64) -> Result<Vec<f32>> {
        self.backlog.samples(start, end)
    }

    fn finish(&self) -> io::Result<()> {
        let backlog = self.backlog.finish();
        self.recording.finish().and(backlog)
    }
}

impl Backlog for RecordingBacklog {
    fn release_before(&self, seconds: f64) {
        self.backlog.release_before(seconds);
    }

    fn failed(&self) -> bool {
        self.backlog.failed()
    }

    fn close(&self) -> io::Result<()> {
        let backlog = self.backlog.close();
        self.recording.finish().and(backlog)
    }
}
