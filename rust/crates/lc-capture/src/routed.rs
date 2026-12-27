//! Both capture lanes use the same device clock and ASR engine. Detectors,
//! pending windows, and sentence groupers must never share audio.
use crate::Capture;
use lc_asr_core::{
    AsrError, EventStream, Result, StreamEvent, StreamEventKind, Window, WindowSegmenter,
};
use parking_lot::Mutex;
use std::sync::Arc;

type Boundary = Arc<Mutex<f64>>;
pub(crate) struct Routed {
    inner: Box<dyn WindowSegmenter>,
    lane: u64,
    boundary: Boundary,
}
impl Routed {
    // Namespace the window before prompt selection and PCM observation.
    fn tag(&self, mut w: Window) -> Window {
        w.segment_id = w.segment_id * 2 + self.lane;
        w
    }
}
impl WindowSegmenter for Routed {
    fn start(&self) -> Option<f64> {
        self.inner.start()
    }
    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
        let windows = self.inner.feed(samples, offset)?;
        let behind = offset + samples.len() as f64 / 16000. - self.lookback_seconds();
        *self.boundary.lock() = self.start().map_or(behind, |s| s.min(behind));
        Ok(windows.into_iter().map(|w| self.tag(w)).collect())
    }
    fn partial(&mut self, end: f64) -> Option<Window> {
        self.inner.partial(end).map(|w| self.tag(w))
    }
    fn flush(&mut self, end: f64) -> Option<Window> {
        self.inner.flush(end).map(|w| self.tag(w))
    }
    fn try_flush(&mut self, end: f64) -> Result<Option<Window>> {
        Ok(self.inner.try_flush(end)?.map(|w| self.tag(w)))
    }
    fn prefer_pauses(&mut self) {
        self.inner.prefer_pauses()
    }
    fn lookback_seconds(&self) -> f64 {
        self.inner.lookback_seconds()
    }
    fn close(&mut self) -> Result<()> {
        self.inner.close()
    }
}
#[derive(Default)]
pub(crate) struct Streams<'a> {
    lanes: Vec<Box<dyn EventStream + 'a>>,
    boundaries: [Boundary; 2],
    pending: Vec<StreamEvent>,
    next_sentence: u64,
}
fn start(e: &StreamEvent) -> f64 {
    e.segment
        .as_ref()
        .map(|s| s.start_seconds)
        .or_else(|| e.sentence.as_ref().map(|s| s.start_seconds))
        .unwrap_or_default()
}
impl<'a> Streams<'a> {
    pub fn route(&self, inner: Box<dyn WindowSegmenter>, lane: usize) -> Box<dyn WindowSegmenter> {
        Box::new(Routed {
            inner,
            lane: lane as u64,
            boundary: self.boundaries[lane].clone(),
        })
    }
    pub fn push(&mut self, stream: Box<dyn EventStream + 'a>) {
        self.lanes.push(stream)
    }
    pub fn read(&self, device: &dyn Capture, a: f64, b: f64) -> Result<[Vec<f32>; 2]> {
        if self.lanes.len() == 2 {
            let pair = device.track_window(a, b)?;
            if pair[0].len() != pair[1].len() {
                return Err(AsrError::new("capture_backlog", "两路音频长度不一致。"));
            }
            Ok(pair)
        } else {
            Ok([device.window(a, b)?.samples().to_vec(), vec![]])
        }
    }
    fn collect(&mut self, events: Vec<StreamEvent>, done: bool) -> Vec<StreamEvent> {
        if self.lanes.len() == 1 {
            return events;
        }
        let mut partials = vec![];
        for e in events {
            if matches!(e.kind, StreamEventKind::Partial) {
                partials.push(e)
            } else {
                self.pending.push(e)
            }
        }
        // A quick interjection may finish first. Hold its final until neither
        // detector can still complete an earlier sentence. Partials stay live.
        self.pending.sort_by(|a, b| start(a).total_cmp(&start(b)));
        let before = if done {
            f64::INFINITY
        } else {
            self.boundaries
                .iter()
                .map(|b| *b.lock())
                .fold(f64::INFINITY, f64::min)
        };
        let n = self.pending.partition_point(|e| start(e) < before);
        let mut out: Vec<_> = self.pending.drain(..n).collect();
        for event in &mut out {
            if let Some(s) = &mut event.sentence {
                s.id = self.next_sentence;
                self.next_sentence += 1
            }
        }
        out.extend(partials);
        out
    }
    pub fn feed(&mut self, pcm: [&[f32]; 2], partial: bool) -> Result<Vec<StreamEvent>> {
        let mut batch = vec![];
        for (stream, x) in self.lanes.iter_mut().zip(pcm) {
            batch.extend(stream.feed(x, partial)?)
        }
        Ok(self.collect(batch, false))
    }
    pub fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        let mut batch = vec![];
        for stream in &mut self.lanes {
            batch.extend(stream.finish()?)
        }
        Ok(self.collect(batch, true))
    }
    pub fn cancel(&mut self) -> Result<()> {
        let mut result = Ok(());
        for s in &mut self.lanes {
            if !s.closed() {
                result = result.and(s.cancel())
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_asr_core::{Segment, Sentence};
    struct Lane {
        idx: usize,
        count: usize,
    }
    impl EventStream for Lane {
        fn feed(&mut self, samples: &[f32], _: bool) -> Result<Vec<StreamEvent>> {
            assert_eq!(samples[0], self.idx as f32);
            self.count += 1;
            let i = self.idx as u64;
            let a = i as f64;
            if self.count + self.idx != 2 {
                return Ok(vec![]);
            }
            let text = if i == 0 { "先发言" } else { "接话" };
            Ok(vec![
                StreamEvent {
                    kind: StreamEventKind::Final,
                    segment: Some(Segment::new(i, a, 3. - a, text)),
                    sentence: None,
                },
                StreamEvent {
                    kind: StreamEventKind::Sentence,
                    segment: None,
                    sentence: Some(Sentence {
                        id: 0,
                        start_seconds: a,
                        end_seconds: 3. - a,
                        text: text.into(),
                        segment_ids: vec![i],
                        boundary: "end".into(),
                    }),
                },
            ])
        }
        fn finish(&mut self) -> Result<Vec<StreamEvent>> {
            Ok(vec![])
        }
        fn cancel(&mut self) -> Result<()> {
            Ok(())
        }
        fn closed(&self) -> bool {
            false
        }
    }
    #[test]
    fn dual_short_response_does_not_replace_open_microphone_turn() {
        let mut s = Streams::default();
        for idx in 0..2 {
            s.push(Box::new(Lane { idx, count: 0 }))
        }
        *s.boundaries[1].lock() = 2.;
        assert!(s.feed([&[0.], &[1.]], true).unwrap().is_empty());
        *s.boundaries[0].lock() = 3.;
        let events = s.feed([&[0.], &[1.]], true).unwrap();
        assert_eq!(events.len(), 4);
        let ids: Vec<_> = events
            .iter()
            .filter_map(|e| e.sentence.as_ref())
            .map(|e| (e.id, e.segment_ids[0]))
            .collect();
        assert_eq!(ids, vec![(0, 0), (1, 1)]);
        assert!(s.finish().unwrap().is_empty());
    }
}
