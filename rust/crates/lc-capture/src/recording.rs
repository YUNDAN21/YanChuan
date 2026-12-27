use std::io;
use std::sync::Arc;

use lc_asr_core::Result;

use crate::spool::pcm_bytes;
use crate::{AudioSink, Backlog};

pub trait RecordingReceiver: Send + Sync {
    fn append_stereo(&self, pcm: &[u8]) -> io::Result<()> {
        let mono: Vec<u8> = pcm
            .chunks_exact(4)
            .flat_map(|p| {
                let a = i16::from_le_bytes([p[0], p[1]]) as i32;
                let b = i16::from_le_bytes([p[2], p[3]]) as i32;
                (((a + b) / 2) as i16).to_le_bytes()
            })
            .collect();
        self.append_pcm(&mono)
    }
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
    fn saves_tracks(&self) -> bool {
        self.backlog.saves_tracks()
    }
    fn append_tracks(&self, mic: &[f32], system: &[f32]) -> io::Result<()> {
        self.backlog.append_tracks(mic, system)?;
        let pairs: Vec<_> = mic.iter().zip(system).flat_map(|(&a, &b)| [a, b]).collect();
        self.recording.append_stereo(&pcm_bytes(&pairs))
    }
    fn tracks(&self, a: f64, b: f64) -> Result<[Vec<f32>; 2]> {
        self.backlog.tracks(a, b)
    }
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

/// Disk overrun buffer for the two devices. Both use the same absolute clock.
/// Each temporary part is released as soon as both recognizers have consumed it.
#[derive(Default)]
pub struct TrackSpool([crate::PcmSpool; 2]);
impl AudioSink for TrackSpool {
    fn saves_tracks(&self) -> bool {
        true
    }
    fn append_tracks(&self, mic: &[f32], system: &[f32]) -> io::Result<()> {
        if mic.len() != system.len() {
            return Err(io::Error::other("两路音频长度不一致"));
        }
        self.0[0].append(mic)?;
        self.0[1].append(system)
    }
    fn tracks(&self, a: f64, b: f64) -> Result<[Vec<f32>; 2]> {
        Ok([self.0[0].samples(a, b)?, self.0[1].samples(a, b)?])
    }
    fn samples(&self, a: f64, b: f64) -> Result<Vec<f32>> {
        let [x, y] = self.tracks(a, b)?;
        Ok(x.into_iter()
            .zip(y)
            .map(|(x, y)| {
                if x == 0. || y == 0. {
                    x + y
                } else {
                    (x + y) * 0.5
                }
            })
            .collect())
    }
    fn duration(&self) -> f64 {
        self.0[0].duration().min(self.0[1].duration())
    }
    fn append(&self, samples: &[f32]) -> io::Result<()> {
        self.append_tracks(samples, samples)
    }
    fn finish(&self) -> io::Result<()> {
        self.0[0].finish().and(self.0[1].finish())
    }
}
impl Backlog for TrackSpool {
    fn release_before(&self, t: f64) {
        for s in &self.0 {
            s.release_before(t)
        }
    }
    fn failed(&self) -> bool {
        self.0.iter().any(Backlog::failed)
    }
    fn close(&self) -> io::Result<()> {
        for s in &self.0 {
            s.close()
        }
        Ok(())
    }
}
