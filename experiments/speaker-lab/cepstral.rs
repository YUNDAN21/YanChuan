//! Independent offline baseline. Cluster small MFCC prototypes to bound memory on long meetings.
use lc_asr_dsp::RealFft;
use serde_json::{Value, json};
use std::f64::consts::PI;
type Vector = [f64; 24];
fn norm(mut v: Vector) -> Vector {
    let n = v.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-10);
    for x in &mut v {
        *x /= n
    }
    v
}
fn sim(a: &Vector, b: &Vector) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn merge(a: Vector, b: Vector, m: usize, n: usize) -> Vector {
    norm(std::array::from_fn(|i| a[i] * m as f64 + b[i] * n as f64))
}
pub fn analyze(samples: &[f32]) -> Vec<Value> {
    let plan = RealFft::new(512);
    let mut fft = plan.buffer();
    let win: [f64; 512] = std::array::from_fn(|i| 0.5 - 0.5 * (2. * PI * i as f64 / 512.).cos());
    let bins: [(usize, f64); 257] = std::array::from_fn(|i| {
        let a = (1. + i as f64 * 31.25 / 700.).ln() / (1. + 8000f64 / 700.).ln() * 25.;
        (a as usize, a.fract())
    });
    let cosine: [[f64; 24]; 12] = std::array::from_fn(|k| {
        std::array::from_fn(|j| ((j as f64 + 0.5) * PI * (k + 1) as f64 / 24.).cos())
    });
    let mut reps: Vec<(Vector, usize)> = vec![];
    let mut chunks = vec![];
    let mut noise = 1e-5f32;
    for (i, block) in samples.chunks(6400).enumerate() {
        let start = i * 6400;
        let power = block.iter().map(|v| v * v).sum::<f32>() / block.len() as f32;
        if power < noise * 1.6 {
            noise = (noise * 1.05).min(power + 1e-7);
        }
        if power < noise * 1.6 || power < 1e-7 {
            continue;
        }
        let region = &samples[start.saturating_sub(3200)..(start + 9600).min(samples.len())];
        let mut mean = [0.; 12];
        let mut sq = [0.; 12];
        let mut n = 0.;
        for frame in region.windows(512).step_by(320) {
            if frame.iter().map(|v| v * v).sum::<f32>() < 512. * noise * 1.5 {
                continue;
            }
            let mut bands = [0.; 27];
            for (y, &(k, w)) in fft
                .forward(
                    frame
                        .iter()
                        .enumerate()
                        .map(|(j, x)| win[j] * f64::from(*x - 0.96 * frame[j.saturating_sub(1)])),
                )
                .iter()
                .zip(&bins)
            {
                let p = y.norm_sqr();
                bands[k] += p * (1. - w);
                bands[k + 1] += p * w;
            }
            let log: [f64; 24] = std::array::from_fn(|j| (bands[j + 1] + 1e-9).ln());
            for k in 0..12 {
                let c = log.iter().zip(&cosine[k]).map(|(x, y)| x * y).sum::<f64>();
                mean[k] += c;
                sq[k] += c * c;
            }
            n += 1.;
        }
        if n < 3. {
            continue;
        }
        let v = norm(std::array::from_fn(|k| {
            if k < 12 {
                mean[k] / n
            } else {
                (sq[k - 12] / n - (mean[k - 12] / n).powi(2)).max(0.).sqrt() * 0.45
            }
        }));
        let best = reps
            .iter()
            .enumerate()
            .map(|(idx, (r, _))| (idx, sim(&v, r)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let label = if let Some((j, s)) = best
            && (s > 0.94 || reps.len() >= 96)
        {
            let (r, c) = reps[j];
            reps[j] = (merge(r, v, c, 1), c + 1);
            j
        } else {
            reps.push((v, 1));
            reps.len() - 1
        };
        chunks.push((i, label))
    }
    let mut parent = (0..reps.len()).collect::<Vec<_>>();
    loop {
        let mut pair = None;
        let mut score = 0.845;
        for (i, (a, m)) in reps.iter().enumerate() {
            if *m == 0 {
                continue;
            }
            for (j, (b, n)) in reps[..i].iter().enumerate() {
                if *n == 0 {
                    continue;
                }
                let s = sim(a, b);
                if s > score {
                    score = s;
                    pair = Some((i, j))
                }
            }
        }
        let Some((i, j)) = pair else { break };
        let (a, m) = reps[i];
        let (b, n) = reps[j];
        reps[j] = (merge(a, b, m, n), m + n);
        reps[i].1 = 0;
        for p in &mut parent {
            if *p == i {
                *p = j
            }
        }
    }
    let mut turns: Vec<(usize, usize, usize)> = vec![];
    let mut labels = vec![];
    for (i, j) in chunks {
        let id = parent[j];
        if !labels.contains(&id) {
            labels.push(id)
        }
        let group = labels.iter().position(|x| *x == id).unwrap() + 1;
        if let Some(last) = turns.last_mut()
            && last.2 == group
            && last.1 == i
        {
            last.1 += 1
        } else {
            turns.push((i, i + 1, group))
        }
    }
    turns.into_iter().map(|(a,b,k)|json!({"start":a as f64*0.4,"end":(b as f64*0.4).min(samples.len() as f64/16000.),"speaker":k})).collect()
}

#[test]
fn continuous_signal_does_not_become_the_noise_floor() {
    let samples: Vec<f32> = (0..60 * 16000)
        .map(|i| (0.06 * (2.0 * PI * 200.0 * i as f64 / 16000.0).sin()) as f32)
        .collect();
    let rows = analyze(&samples);
    let mut end = 0.0;
    for row in rows {
        assert_eq!(row["start"].as_f64().unwrap(), end);
        end = row["end"].as_f64().unwrap();
    }
    assert_eq!(end, 60.0);
}
