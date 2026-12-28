//! Online turn boundaries for a single final ASR window. No model or audio I/O.
use crate::dot;

const RATE: usize = 16_000;
const HOP: usize = 320;
#[derive(Default, Clone, Copy)]
struct Frame {
    count: u16,
    silent: f32,
    overlap: f32,
}
#[derive(Default)]
pub struct Boundaries {
    frames: Vec<Frame>,
    votes: Vec<f64>,
    transitions: Vec<Transition>,
}

#[derive(Clone, Copy)]
struct Transition {
    window: isize,
    left: usize,
    right: usize,
}

/// Original UTF-8 byte offset and sample number. Both point to the next turn.
#[derive(Debug, Clone, Copy)]
pub struct Cut {
    pub byte: usize,
    pub sample: usize,
}
impl Boundaries {
    pub fn new(samples: usize) -> Self {
        Self {
            frames: vec![Frame::default(); samples.div_ceil(HOP)],
            votes: Vec::new(),
            transitions: Vec::new(),
        }
    }

    /// One 10-second pyannote powerset window. Speaker IDs are local to this
    /// window. Only change times and silence probabilities are comparable.
    pub fn observe(&mut self, start: isize, logits: &[f32]) -> bool {
        if logits.len() != 589 * 7 || !logits.iter().all(|x| x.is_finite()) {
            return false;
        }
        let mut labels = [0u8; 589];
        let mut probabilities = [(0., 0.); 589];
        for (i, row) in logits.chunks_exact(7).enumerate() {
            let (best, &peak) = row
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            let mut sum = 0.;
            let mut both = 0.;
            for (id, s) in row.iter().enumerate() {
                let p = (s - peak).exp();
                sum += p;
                if id >= 4 {
                    both += p;
                }
            }
            probabilities[i] = ((row[0] - peak).exp() / sum, both / sum);
            if sum < 1.97 {
                labels[i] = best as u8;
            }
        }
        for (k, f) in self.frames.iter_mut().enumerate() {
            let i = ((k * HOP) as isize - start - 495 + 135) / 270;
            if (12..577).contains(&i) {
                let (silence, overlap) = probabilities[i as usize];
                f.count += 1;
                f.silent += silence;
                f.overlap += overlap;
            }
        }
        let mut runs: Vec<(usize, usize, u8, usize)> = vec![];
        let mut a = 0;
        while a < labels.len() {
            let v = labels[a];
            let mut b = a + 1;
            while b < labels.len() && labels[b] == v {
                b += 1;
            }
            if (1..=3).contains(&v) && b - a >= 9 {
                if let Some(last) = runs.last_mut()
                    && last.2 == v
                    && a - last.1 <= 30
                {
                    last.1 = b;
                    last.3 += b - a;
                } else {
                    runs.push((a, b, v, b - a));
                }
            }
            a = b;
        }
        for pair in runs.windows(2) {
            let (_, b, v, n) = pair[0];
            let (c, _, u, k) = pair[1];
            if v == u
                || n.min(k) < 21
                || n.max(k) < 30
                || c - b > 89
                || labels[b..c].iter().filter(|&&x| x >= 4).count() > 11
            {
                continue;
            }
            let offset = (495 + (b + c - 1) * 135) as f64 / RATE as f64;
            if (0.85..=9.15).contains(&offset) {
                if n.min(k) >= 30 {
                    self.votes.push(start as f64 / RATE as f64 + offset);
                }
                let frame =
                    |i: usize| ((start + 495 + (i * 270) as isize).max(0) as usize + HOP / 2) / HOP;
                let (left, right) = (frame(b), frame(c));
                if left >= 24 && right + 18 < self.frames.len() {
                    self.transitions.push(Transition {
                        window: start,
                        left,
                        right,
                    });
                }
            }
        }
        true
    }

    /// Split only with independent evidence for *both* a change in voice
    /// and a plausible text boundary. A pause alone never implies a change.
    pub fn resolve<E>(
        mut self,
        text: &str,
        pcm: &[f32],
        mut vector: impl FnMut(&[f32]) -> Result<Option<Vec<f32>>, E>,
    ) -> Result<Vec<Cut>, E> {
        let len = self.frames.len();
        if len < 60 || pcm.len().div_ceil(HOP) != len {
            return Ok(vec![]);
        }
        let mut speech = vec![0usize; len + 1];
        let quiet = |i: usize| self.frames[i].silent > 0.57 * self.frames[i].count as f32;
        let mut pauses = vec![];
        let mut i = 0;
        while i < len {
            if quiet(i) {
                let a = i;
                while i < len && quiet(i) {
                    speech[i + 1] = speech[i];
                    i += 1
                }
                if i - a >= 7 && a > 0 && i < len {
                    pauses.push((a, i))
                }
            } else {
                speech[i + 1] = speech[i] + 1;
                i += 1;
            }
        }
        self.votes.sort_by(f64::total_cmp);
        let mut candidates = vec![];
        for (at, &(a, b)) in pauses.iter().enumerate() {
            if b - a > 75 {
                continue;
            }
            let left = a
                .saturating_sub(115)
                .max(if at == 0 { 0 } else { pauses[at - 1].1 });
            let right = (b + 115).min(pauses.get(at + 1).map_or(len - 1, |p| p.0));
            let width = (a - left).min(right - b);
            if width < 32
                || (speech[a] - speech[left]) * 100 < (a - left) * 76
                || (speech[right] - speech[b]) * 100 < (right - b) * 76
            {
                continue;
            }
            if self.frames[left..right]
                .iter()
                .filter(|f| f.overlap > 0.5 * f.count as f32)
                .count()
                > 10
            {
                continue;
            }
            let mid = (a + b) as f64 * 0.01;
            let support = self
                .votes
                .iter()
                .filter(|&&t| (t - mid).abs() < 0.22)
                .count();
            if support < 2 && width < 48 {
                continue;
            }
            let Some(x) = vector(&pcm[left * HOP..a * HOP])? else {
                continue;
            };
            let Some(y) = vector(&pcm[b * HOP..right * HOP])? else {
                continue;
            };
            let similarity = dot(&x, &y);
            if similarity < 0.25 && width >= 48
                || support >= 2 && similarity < 0.36
                || support >= 3 && similarity < 0.48
            {
                candidates.push(((a + b) / 2, support));
            }
        }
        // A clean hand-off without a pause needs agreement from three views.
        let mut votes = self.votes.as_slice();
        while let Some(&first) = votes.first() {
            let n = votes.partition_point(|t| *t - first <= 0.38);
            let m = (votes[n / 2] * 50.).round() as usize;
            if n >= 3
                && m >= 32
                && m + 32 < len
                && !pauses.iter().any(|&(a, b)| m + 12 >= a && m <= b + 12)
                && !self.frames[m - 15..m + 15]
                    .iter()
                    .any(|f| f.overlap > 0.45 * f.count as f32)
                && let Some(x) = vector(&pcm[m.saturating_sub(95) * HOP..m * HOP])?
                && let Some(y) = vector(&pcm[m * HOP..((m + 95) * HOP).min(pcm.len())])?
                && dot(&x, &y) < 0.25
            {
                candidates.push((m, n))
            }
            votes = &votes[n..];
        }
        candidates.sort_unstable();
        let mut cuts = place(text, &speech, &candidates);
        // A short reply may have less than half a second of high-confidence
        // frames. Ask for agreement across windows, independent acoustic
        // evidence and a sentence end before adding a boundary.
        if text.contains(['。', '！', '？', '!', '?']) {
            self.short_turns(text, pcm, &speech, &mut cuts, &mut vector)?;
        }
        Ok(cuts)
    }

    fn short_turns<E>(
        &self,
        text: &str,
        pcm: &[f32],
        speech: &[usize],
        cuts: &mut Vec<Cut>,
        vector: &mut impl FnMut(&[f32]) -> Result<Option<Vec<f32>>, E>,
    ) -> Result<(), E> {
        let len = self.frames.len();
        let mut tested = Vec::<usize>::new();
        for a in &self.transitions {
            let Some(b) = self.transitions.iter().find(|b| {
                b.window != a.window
                    && a.left.abs_diff(b.left) <= 7
                    && a.right.abs_diff(b.right) <= 7
            }) else {
                continue;
            };
            let start = (a.left + b.left) / 2;
            let end = (a.right + b.right) / 2;
            if end - start > 54
                || self.frames[start - 12..end + 12]
                    .iter()
                    .any(|f| f.count == 0 || f.overlap > 0.40 * f.count as f32)
            {
                continue;
            }
            let mid = (start + end) / 2;
            if tested.iter().any(|i| i.abs_diff(mid) <= 12) {
                continue;
            }
            tested.push(mid);
            // Look for a local energy minimum in the uncertain interval.
            // Do not cut into a quiet reply just because the model took a
            // few frames to recognise its voice.
            let power = |i: usize| {
                pcm[(i - 1) * HOP..(i + 2) * HOP]
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
                    / (3 * HOP) as f32
            };
            let low = (start.saturating_sub(5)..=end + 4)
                .min_by(|&i, &j| power(i).total_cmp(&power(j)))
                .unwrap();
            let valley =
                power(low) < 0.0001 && power(low) * 25. < power(start - 10).min(power(end + 9));
            if !valley && end - start > 8 {
                continue;
            }
            let t = if valley { low } else { mid };
            if t < 32 || t + 32 >= len || cuts.iter().any(|c| c.sample.abs_diff(t * HOP) < 32 * HOP)
            {
                continue;
            }
            let Some(cut) = place(text, speech, &[(t, 2)]).into_iter().next() else {
                continue;
            };
            if !text[..cut.byte].ends_with(['。', '！', '？', '!', '?']) {
                continue;
            }
            let pos = cuts.partition_point(|c| c.sample < cut.sample);
            let lo = if pos == 0 { 0 } else { cuts[pos - 1].byte };
            let hi = cuts.get(pos).map_or(text.len(), |c| c.byte);
            if !(lo < cut.byte && cut.byte < hi)
                || [&text[lo..cut.byte], &text[cut.byte..hi]]
                    .iter()
                    .any(|s| s.chars().filter(|c| c.is_alphanumeric()).take(2).count() < 2)
            {
                continue;
            }
            // A neighbouring turn already delimits the available evidence.
            let from = if pos == 0 { 0 } else { cuts[pos - 1].sample };
            let to = cuts.get(pos).map_or(pcm.len(), |c| c.sample);
            let left = &pcm[from.max(t.saturating_sub(95) * HOP)..t * HOP];
            let right = &pcm[t * HOP..((t + 95) * HOP).min(to)];
            if left.len().min(right.len()) < 10400
                || crate::quality(left).0 < 0.45
                || crate::quality(right).0 < 0.45
            {
                continue;
            }
            if let Some(x) = vector(left)?
                && let Some(y) = vector(right)?
                && !x.is_empty()
                && x.len() == y.len()
                && dot(&x, &y) < if valley { 0.36 } else { 0.22 }
            {
                cuts.insert(pos, cut);
            }
        }
        Ok(())
    }
}

// Match voiced duration to punctuation only when the boundary is unambiguous.
// Keep UTF-8 and punctuation verbatim. No proportional cut inside words.
fn place(text: &str, speech: &[usize], changes: &[(usize, usize)]) -> Vec<Cut> {
    let mut units = 0;
    let mut stops = vec![];
    for (idx, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            units += 1
        }
        if "，。！？；：、,!?;:".contains(ch) && units >= 2 {
            let byte = idx + ch.len_utf8();
            // A time, ratio or thousands separator is not a turn boundary.
            if ",:：".contains(ch)
                && text[..idx].ends_with(char::is_numeric)
                && text[byte..].starts_with(char::is_numeric)
            {
                continue;
            }
            let strong = "。！？!?".contains(ch);
            if text[byte..].starts_with(char::is_alphanumeric) {
                stops.push((units, byte, strong));
            }
        }
    }
    let duration = *speech.last().unwrap_or(&0);
    if units < 4 || duration < 40 {
        return vec![];
    }
    let mut cuts = vec![];
    let mut prev = (0, 0);
    for &(t, _) in changes {
        if t < prev.0 + 32 || t + 32 >= speech.len() {
            continue;
        }
        let estimated = units as f64 * speech[t] as f64 / duration as f64;
        // A comma immediately after a short response ("？啊，") must
        // not take precedence over a question ending at the acoustic gap.
        let mut options = stops
            .iter()
            .filter(|(k, _, _)| *k >= prev.1 + 2 && *k + 2 <= units)
            .map(|&(k, byte, strong)| {
                let distance = (estimated - k as f64).abs();
                (
                    distance + if strong { 0. } else { 1.25 },
                    k,
                    byte,
                    distance,
                    strong,
                )
            })
            .collect::<Vec<_>>();
        options.sort_by(|a, b| a.0.total_cmp(&b.0));
        if let Some(&(cost, n, byte, distance, strong)) = options.first()
            && (strong || (speech.len() <= 800 && distance <= 1.25))
            && distance <= (units as f64 * 0.10).clamp(1.5, 3.0)
            && options.get(1).is_none_or(|x| x.0 > cost + 1.)
        {
            cuts.push(Cut {
                byte,
                sample: t * HOP,
            });
            prev = (t, n);
        }
    }
    cuts
}

#[derive(Default, Clone)]
pub struct Tracker {
    groups: Vec<(u8, Vec<f32>)>,
    previous: std::collections::BTreeMap<u8, Last>,
}
#[derive(Clone)]
struct Last {
    end: f64,
    group: u32,
    tail: Vec<f32>,
    stability: f32,
    carried: bool,
    short: bool,
}
#[derive(Clone, Copy, Default, Debug)]
pub struct Assignment {
    pub group: u32,
    pub continued: bool,
}
impl Tracker {
    pub fn break_chain(&mut self) {
        self.previous.clear();
    }
    /// Match in chronological order. The previous tail can disambiguate one
    /// uncertain turn, never teach an anchor or propagate through a chain.
    pub fn assign(
        &mut self,
        source: u8,
        start: f64,
        end: f64,
        voice: Vec<f32>,
        head: &[f32],
        tail: Vec<f32>,
    ) -> Assignment {
        let stability = dot(head, &tail);
        let prev = self
            .previous
            .remove(&source)
            .filter(|p| (-0.02..=1.2).contains(&(start - p.end)));
        let boundary = prev.as_ref().map_or(-1., |p| dot(&p.tail, head));
        let mut ranked: Vec<_> = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, g)| g.0 == source)
            .map(|(i, g)| (dot(&g.1, &voice), i as u32 + 1))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (score, best) = ranked.first().copied().unwrap_or((0., 0));
        let mut group = 0;
        let mut carried = false;
        if score >= 0.43 && ranked.get(1).is_none_or(|r| score - r.0 >= 0.055) {
            group = best;
        } else if end - start >= 2.1 && stability > 0.38 && score < 0.34 && self.groups.len() < 32 {
            self.groups.push((source, voice));
            group = self.groups.len() as u32;
        } else if let Some(p) = prev.as_ref()
            && !p.carried
            && p.group != 0
            && ranked.iter().any(|&(s, id)| id == p.group && s >= 0.4)
            && boundary >= 0.68
            && stability.min(p.stability) >= 0.4
        {
            group = p.group;
            carried = true;
        }
        let continued = prev.is_some_and(|p| {
            group != 0
                && p.group == group
                && stability.min(p.stability) >= 0.35
                && boundary
                    >= if end - start < 1.5 || p.short {
                        0.65
                    } else {
                        0.50
                    }
        });
        self.previous.insert(
            source,
            Last {
                end,
                group,
                tail,
                stability,
                carried,
                short: end - start < 1.5,
            },
        );
        Assignment { group, continued }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_reply_requires_two_windows_distinct_voices_and_a_sentence_end() {
        // A short response with only 26 confident frames. The quietest
        // point precedes the midpoint between the two confident runs.
        let mut pcm: Vec<f32> = (0..48900)
            .map(|i| if i % 2 == 0 { 0.1 } else { -0.1 })
            .collect();
        pcm[80 * HOP..83 * HOP].fill(0.);
        let probe = |text: &str, windows: &[isize], changed: bool, overlap: bool, pcm: &[f32]| {
            let mut b = Boundaries::new(pcm.len());
            for &start in windows {
                let mut logits = vec![-15.; 589 * 7];
                for (i, row) in logits.chunks_exact_mut(7).enumerate() {
                    let t = start + 495 + 270 * i as isize;
                    if (1800..24300).contains(&t) {
                        row[1] = 0.;
                    } else if (37400..44400).contains(&t) {
                        row[2] = 0.;
                    } else if overlap && (25600..26800).contains(&t) {
                        row[4] = 0.;
                    } else {
                        row[..3].copy_from_slice(&[0., -0.2, -0.25]);
                    }
                }
                assert!(b.observe(start, &logits));
            }
            assert!(b.votes.is_empty());
            let mut second = false;
            b.resolve(text, pcm, |_| {
                let other = second && changed;
                second = true;
                Ok::<_, ()>(Some(if other { vec![0., 1.] } else { vec![1., 0.] }))
            })
            .unwrap()
        };
        let text = "我觉得很合适。嗯，好的呀。";
        let views = &[-71104, -111104];
        let cuts = probe(text, views, true, false, &pcm);
        assert_eq!(cuts.len(), 1);
        assert_eq!(cuts[0].sample, 81 * HOP);
        assert_eq!(&text[cuts[0].byte..], "嗯，好的呀。");
        assert!(probe(text, views, false, false, &pcm).is_empty());
        assert!(probe(text, views, true, true, &pcm).is_empty());
        assert!(probe(text, &views[..1], true, false, &pcm).is_empty());
        assert!(probe(text, &[views[0]; 2], true, false, &pcm).is_empty());
        assert!(probe("我觉得很合适，嗯，好的呀。", views, true, false, &pcm).is_empty());
        pcm[83 * HOP..].fill(0.);
        assert!(probe(text, views, true, false, &pcm).is_empty());
    }
    #[test]
    fn punctuation_needs_one_clear_anchor_and_preserves_utf8() {
        let speech = (0..=120).collect::<Vec<_>>();
        let text = "可以吗？没问题。";
        let got = place(text, &speech, &[(60, 3)]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (&text[..got[0].byte], &text[got[0].byte..]),
            ("可以吗？", "没问题。")
        );
        assert_eq!(got[0].sample, 19200);
        assert!(place("不确定是哪一段", &speech, &[(60, 3)]).is_empty());
        assert!(place("好的，明白，收到。", &speech, &[(60, 3)]).is_empty());
        for text in ["下午12:34出发", "比例12：34合理", "约有12,345人"] {
            assert!(place(text, &speech, &[(60, 3)]).is_empty());
        }
    }
    #[test]
    fn a_pause_needs_different_voices_and_malformed_outputs_are_rejected() {
        let mut b = Boundaries::new(160000);
        assert!(!b.observe(0, &[0.; 17]));
        assert!(!b.observe(0, &[f32::NAN; 589 * 7]));
        let pcm = vec![0.1; 160000];
        let mut logits = vec![-15.; 589 * 7];
        for (i, row) in logits.chunks_exact_mut(7).enumerate() {
            row[if (282..307).contains(&i) { 0 } else { 2 }] = 0.;
        }
        for changed in [false, true] {
            let mut b = Boundaries::new(pcm.len());
            assert!(b.observe(0, &logits));
            let mut second = false;
            let cuts = b
                .resolve("第一段。第二段。", &pcm, |_| {
                    let other = second && changed;
                    second = true;
                    Ok::<_, ()>(Some(if other { vec![0., 1.] } else { vec![1., 0.] }))
                })
                .unwrap();
            assert_eq!(cuts.len(), usize::from(changed));
        }
    }
    #[test]
    fn an_ambiguous_match_cannot_borrow_another_groups_score() {
        let mut tracker = Tracker::default();
        let a = vec![1., 0., 0.];
        let b = vec![0., 1., 0.];
        tracker.assign(1, 0., 3., b.clone(), &b, b.clone());
        tracker.assign(1, 3., 6., a.clone(), &a, a.clone());
        let weak = vec![0.1, 0.41, 0.906];
        let next = tracker.assign(1, 6., 7., weak, &a, a.clone());
        assert_eq!(next.group, 0);
        assert!(!next.continued);
    }
    #[test]
    fn only_clear_adjacent_same_source_speech_continues() {
        let mut tracker = Tracker::default();
        let who = vec![1., 0.];
        let mut next = |src, a: f64, b: f64, voice: &Vec<f32>| {
            tracker.assign(src, a, b, voice.clone(), voice, voice.clone())
        };
        let first = next(1, 0., 4., &who);
        let second = next(1, 4.5, 7., &who);
        assert_eq!(first.group, second.group);
        assert!(second.continued);
        assert!(!next(1, 10., 13., &who).continued);
        let system = next(2, 13.3, 16., &who);
        assert!(!system.continued);
        assert_ne!(first.group, system.group);
        assert!(!next(2, 16., 19., &vec![0., 1.]).continued);
        tracker.break_chain();
        assert!(
            !tracker
                .assign(2, 19., 22., who.clone(), &who, who.clone())
                .continued
        );
    }
}
