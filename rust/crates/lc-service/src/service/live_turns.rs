//! Ordered, bounded work on finalized live utterances only. Caption events
//! and file cursors never pass through this queue.
use super::*;
use lc_meetings::store::{LiveTurn, TurnSource};
use lc_ort::{InferenceSession, Tensor};
use lc_voice::turns::{Assignment, Boundaries, Tracker};
use lc_voice::worker::{Stop, Worker};

pub(super) struct Final {
    pub key: String,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub original: Option<String>,
    pub first: Option<String>,
    pub suggestion: Option<String>,
    pub source: Option<TurnSource>,
    pub pcm: Option<Vec<f32>>,
}
#[derive(Clone, Copy)]
struct Part {
    from: usize,
    to: usize,
    left: usize,
    right: usize,
    start: f64,
    end: f64,
    label: Assignment,
}
impl Final {
    fn whole(&self) -> Part {
        Part {
            from: 0,
            to: self.text.len(),
            left: 0,
            right: self.pcm.as_ref().map_or(0, Vec::len),
            start: self.start,
            end: self.end,
            label: Assignment::default(),
        }
    }
    fn write(
        &self,
        service: &Shared,
        store: &MeetingStore,
        id: &str,
        parts: &[Part],
    ) -> Result<()> {
        let rows = parts
            .iter()
            .map(|p| LiveTurn {
                start: p.start,
                end: p.end,
                continued: p.label.continued,
                trace: RecognizedText {
                    text: &self.text[p.from..p.to],
                    original: self.original.as_deref(),
                    speaker: Some(p.label.group),
                }
                .with_first_pass(self.first.as_deref())
                .with_suggestion(self.suggestion.as_deref())
                .with_source(self.source),
            })
            .collect();
        let _commands = service.commands.lock();
        let stored = store.append_live_turns(&self.key, rows)?;
        for (entry, p) in stored.into_iter().zip(parts) {
            service.publish_entry(
                id,
                Some(entry.clone()),
                Some(p.label.group),
                self.source,
                p.label.continued,
            );
            let pcm = self.pcm.as_ref().map(|x| x[p.left..p.right].to_vec());
            service.queue_voice(Some(entry), pcm, self.source);
        }
        service.publish_export(store.directory(), store.export_error(), false);
        Ok(())
    }
}

struct Detector {
    segment: lc_ort::CpuSession,
    worker: Worker,
    tracker: Tracker,
}
impl Detector {
    fn open(model: &Path, exe: &Path, dll: &Path, stop: Stop) -> Option<Self> {
        let segment = lc_ort::cpu_session(model.join("segmentation.onnx"), dll, 2).ok()?;
        if !segment.has_inputs(&["x"]) {
            return None;
        }
        Some(Self {
            segment,
            worker: Worker::open(exe, model, stop).ok()?,
            tracker: Tracker::default(),
        })
    }
    fn cuts(&mut self, pcm: &[f32], text: &str) -> std::io::Result<Vec<lc_voice::turns::Cut>> {
        let mut changes = Boundaries::new(pcm.len());
        let mut window = vec![0.; 160000];
        let mut start = pcm.len() as isize - 120000;
        while start + 160000 > 0 {
            window.fill(0.);
            let lo = start.max(0) as usize;
            let hi = pcm.len().min((start + 160000) as usize);
            let dest = (-start).max(0) as usize;
            window[dest..dest + hi - lo].copy_from_slice(&pcm[lo..hi]);
            let output = self
                .segment
                .run(&[(
                    "x",
                    Tensor::F32 {
                        shape: &[1, 1, 160000],
                        data: &window,
                    },
                )])
                .map_err(|_| std::io::Error::other("segmentation"))?;
            if !output.first().is_some_and(|x| changes.observe(start, x)) {
                return Err(std::io::Error::other("segmentation output"));
            }
            start -= 40000;
        }
        changes.resolve(text, pcm, |clip| self.worker.try_vector(clip))
    }
    fn assign(&mut self, pcm: &[f32], source: u8, p: &Part) -> std::io::Result<Assignment> {
        let x = &pcm[p.left..p.right];
        if x.len() >= 10400 && lc_voice::quality(x).0 >= 0.45 {
            let center = if x.len() >= 128000 {
                &x[x.len() / 2 - 59200..x.len() / 2 + 59200]
            } else {
                x
            };
            if let Some(v) = self.worker.try_vector(center)? {
                let (head, tail) = if x.len() <= 48000 {
                    (v.clone(), v.clone())
                } else {
                    let Some(h) = self.worker.try_vector(&x[..48000])? else {
                        self.tracker.break_chain();
                        return Ok(Assignment::default());
                    };
                    let Some(t) = self.worker.try_vector(&x[x.len() - 48000..])? else {
                        self.tracker.break_chain();
                        return Ok(Assignment::default());
                    };
                    (h, t)
                };
                return Ok(self.tracker.assign(source, p.start, p.end, v, &head, tail));
            }
        }
        self.tracker.break_chain();
        Ok(Assignment::default())
    }
    fn analyze(&mut self, line: &Final) -> std::io::Result<Vec<Part>> {
        let Some(pcm) = line.pcm.as_deref() else {
            self.tracker.break_chain();
            return Ok(vec![line.whole()]);
        };
        let channel = match line.source {
            Some(TurnSource::Microphone) => 1,
            Some(TurnSource::System) => 2,
            None => 0,
            Some(TurnSource::Mixed) => {
                self.tracker.break_chain();
                return Ok(vec![line.whole()]);
            }
        };
        let mut parts = vec![];
        let mut rest = line.whole();
        // Never misattribute the alternative spelling of an entire sentence
        // to one fragment, or split text without matching sample bounds.
        if pcm.len() >= 20800
            && pcm.len() <= 960000
            && line.original.is_none()
            && line.first.is_none()
            && line.suggestion.is_none()
            && (line.end - line.start - pcm.len() as f64 / 16000.).abs() <= 0.025
        {
            for cut in self.cuts(pcm, &line.text)? {
                let time = line.start + cut.sample as f64 / 16000.;
                parts.push(Part {
                    to: cut.byte,
                    right: cut.sample,
                    end: time,
                    ..rest
                });
                rest.from = cut.byte;
                rest.left = cut.sample;
                rest.start = time;
            }
        }
        parts.push(rest);
        let mut result = Vec::<Part>::new();
        for mut part in parts {
            part.label = self.assign(pcm, channel, &part)?;
            if part.label.continued
                && let Some(last) = result.last_mut()
            {
                last.to = part.to;
                last.end = part.end;
                last.right = part.right;
            } else {
                result.push(part)
            }
        }
        Ok(result)
    }
}

impl Shared {
    // The receiver must drain before finish_meeting, even when capture stops.
    // Drop the sender before joining, never hold the command lock while sending.
    pub(super) fn with_finals(
        &self,
        id: &str,
        store: Option<&MeetingStore>,
        session: &Session,
        run: impl FnOnce(Option<&Sender<Final>>) -> Result<()>,
    ) -> Result<()> {
        let Some(store) = store else { return run(None) };
        if !session.speakers {
            return run(None);
        }
        let paths = self.voices.lock().live_paths();
        let Some((exe, model)) = paths else {
            self.emit_session(
                id,
                "capture.warning",
                json!("发言人识别模型未就绪，本场仅按声音初步分组。可在设置中下载完整模型。"),
            );
            return run(None);
        };
        let (tx, rx) = bounded::<Final>(8);
        thread::scope(|scope| {
            let stop = session.finalizer_stop.clone();
            let child_stop = stop.clone();
            let result = thread::Builder::new()
                .name("meeting-final-turns".into())
                .spawn_scoped(scope, move || {
                    let mut detector = catch_unwind(AssertUnwindSafe(|| {
                        Detector::open(&model, &exe, &self.ort_library, child_stop)
                    }))
                    .ok()
                    .flatten();
                    let mut warned = false;
                    for line in rx.iter() {
                        let mut parts = None;
                        if session.cancel.is_set()
                            || session.finalizer_stop.stopped()
                            || rx.len() >= 4
                        {
                            if let Some(model) = &mut detector {
                                model.tracker.break_chain();
                            }
                        } else if let Some(active) = detector.as_mut() {
                            parts = catch_unwind(AssertUnwindSafe(|| active.analyze(&line)))
                                .ok()
                                .and_then(|r| r.ok());
                            if parts.is_none() {
                                detector = None;
                            }
                        }
                        if parts.is_none() && !warned && !session.cancel.is_set() {
                            warned = true;
                            self.emit_session(
                                id,
                                "capture.warning",
                                json!("部分发言未能分段，已保留完整转写。"),
                            );
                        }
                        let fallback = [line.whole()];
                        if let Err(e) =
                            line.write(self, store, id, parts.as_deref().unwrap_or(&fallback))
                        {
                            session.cancel.set();
                            return Err(e);
                        }
                    }
                    Ok(())
                });
            let Ok(join) = result else { return run(None) };
            let outcome = run(Some(&tx));
            drop(tx);
            if outcome.is_err() || session.cancel.is_set() {
                stop.cancel();
            }
            join.join()
                .map_err(|_| ServiceError::request_failed("无法保存定稿的发言。"))??;
            outcome
        })
    }
}
