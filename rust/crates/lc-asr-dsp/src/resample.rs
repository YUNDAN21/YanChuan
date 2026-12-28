use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::{kaiser, sinc, sum_f64};

/// Supported input and output types for polyphase resampling.
pub trait ResampleSample: Copy + Into<f64> {
    fn from_f64(sample: f64) -> Self;
}

impl ResampleSample for f32 {
    fn from_f64(sample: f64) -> Self {
        sample as Self
    }
}

impl ResampleSample for f64 {
    fn from_f64(sample: f64) -> Self {
        sample
    }
}

struct Filter {
    ratio: (usize, usize),
    taps: Vec<f64>,
    bank: Vec<Vec<f64>>,
    skip: usize,
}

thread_local! {
    static FILTERS: RefCell<VecDeque<Rc<Filter>>> =
        const { RefCell::new(VecDeque::new()) };
}

fn design(up: usize, down: usize) -> Filter {
    let max_rate = up.max(down);
    let half_len = 10 * max_rate;
    let size = 2 * half_len + 1;
    let cutoff = 1.0 / max_rate as f64;
    let mut taps: Vec<_> = kaiser(size, 5.0)
        .into_iter()
        .enumerate()
        .map(|(index, window)| {
            let offset = index as f64 - half_len as f64;
            cutoff * sinc(cutoff * offset) * window
        })
        .collect();
    let gain = sum_f64(&taps);
    for tap in &mut taps {
        *tap = *tap / gain * up as f64;
    }
    let pre_pad = down - half_len % down;
    let mut padded = vec![0.0; pre_pad];
    padded.extend(taps);
    let width = padded.len().div_ceil(up);
    let bank = (0..up)
        .map(|phase| {
            (0..width)
                .rev()
                .map(|tap| padded.get(phase + tap * up).copied().unwrap_or(0.0))
                .collect()
        })
        .collect();
    Filter {
        ratio: (up, down),
        taps: padded,
        bank,
        skip: (half_len + pre_pad) / down,
    }
}

fn filter(up: usize, down: usize) -> Rc<Filter> {
    FILTERS.with_borrow_mut(|filters| {
        if let Some(index) = filters.iter().position(|filter| filter.ratio == (up, down)) {
            let filter = filters.remove(index).unwrap();
            filters.push_front(Rc::clone(&filter));
            return filter;
        }
        let filter = Rc::new(design(up, down));
        if filters.len() == 32 {
            filters.pop_back();
        }
        filters.push_front(Rc::clone(&filter));
        filter
    })
}

/// Kaiser-windowed polyphase resampling. The result keeps the input precision
/// and has ceil(input length * up / down) samples.
///
/// Both factors must be positive.
pub fn resample_poly<T: ResampleSample>(samples: &[T], up: usize, down: usize) -> Vec<T> {
    assert!(up > 0 && down > 0, "resampling factors must be positive");
    let factor = gcd(up, down);
    let (up, down) = (up / factor, down / factor);
    if up == down || samples.is_empty() {
        return samples.to_vec();
    }

    let input: Vec<f64> = samples.iter().map(|sample| (*sample).into()).collect();
    let count = (input.len() * up).div_ceil(down);
    let filter = filter(up, down);
    if up == 1 {
        return (0..count)
            .map(|index| {
                T::from_f64(convolve_at(
                    &input,
                    &filter.taps,
                    (filter.skip + index) * down,
                ))
            })
            .collect();
    }

    let width = filter.bank[0].len();
    let mut padded = vec![0.0; width - 1];
    padded.extend(input);
    let last = ((filter.skip + count - 1) * down) / up;
    padded.resize(padded.len().max(last + width), 0.0);

    let mut output = vec![T::from_f64(0.0); count];
    for phase_start in 0..up.min(count) {
        let position = (filter.skip + phase_start) * down;
        let mut base = position / up;
        let taps = &filter.bank[position % up];
        let results = output[phase_start..].iter_mut().step_by(up);
        let rows = results.len();
        for (row, result) in results.enumerate() {
            let input = &padded[base..base + width];
            let sum = if down >= width && rows > 1 {
                matvec_dot(input, taps, row, rows)
            } else {
                dot(input, taps.iter().copied())
            };
            *result = T::from_f64(sum);
            base += down;
        }
    }
    output
}

// Nonoverlapping windows with multiple rows take NumPy's BLAS matvec path.
// Match the Haswell OpenBLAS kernel used by the Python reference. Groups of
// four output rows use four fused lanes; trailing rows use unfused lanes.
fn matvec_dot(input: &[f64], taps: &[f64], row: usize, rows: usize) -> f64 {
    let aligned = input.len() - input.len() % 4;
    let pairs = input[..aligned]
        .iter()
        .copied()
        .zip(taps[..aligned].iter().copied());
    let sum = if row < rows - rows % 4 {
        let mut lanes = [0.0; 4];
        for (index, (sample, tap)) in pairs.enumerate() {
            let lane = &mut lanes[index % 4];
            *lane = sample.mul_add(tap, *lane);
        }
        (lanes[0] + lanes[2]) + (lanes[1] + lanes[3])
    } else if row < rows - rows % 2 {
        let mut lanes = [0.0; 2];
        for (index, (sample, tap)) in pairs.enumerate() {
            lanes[index % 2] += sample * tap;
        }
        lanes[0] + lanes[1]
    } else {
        let mut lanes = [0.0; 4];
        for (index, (sample, tap)) in pairs.enumerate() {
            lanes[index % 4] += sample * tap;
        }
        (lanes[0] + lanes[2]) + (lanes[1] + lanes[3])
    };
    let taps = &taps[aligned..];
    match &input[aligned..] {
        [] => sum,
        [a] => a.mul_add(taps[0], sum),
        [a, b] => sum + a.mul_add(taps[0], b * taps[1]),
        [a, b, c] => sum + c.mul_add(taps[2], a.mul_add(taps[0], b * taps[1])),
        _ => unreachable!("at most three unaligned taps"),
    }
}
fn convolve_at(input: &[f64], taps: &[f64], position: usize) -> f64 {
    // NumPy swaps the operands when the signal is shorter than the filter.
    let (long, short) = if input.len() < taps.len() {
        (taps, input)
    } else {
        (input, taps)
    };
    let start = (position + 1).saturating_sub(short.len());
    let end = (position + 1).min(long.len());
    if end <= start {
        return 0.0;
    }
    let short_start = position + 1 - end;
    let short_end = position + 1 - start;
    dot(
        &long[start..end],
        short[short_start..short_end].iter().rev().copied(),
    )
}

fn dot(left: &[f64], right: impl Iterator<Item = f64>) -> f64 {
    left.iter()
        .zip(right)
        .fold(0.0, |sum, (left, right)| sum + left * right)
}

/// Input frames needed on either side of a packet, and the alignment
/// period that preserves the phase of the 16 kHz polyphase filter.
pub fn context_16k(rate: u32) -> (usize, usize) {
    let input = rate as usize;
    let period = input / gcd(16_000, input);
    // The kernel in design() spans 10 samples on either side in the
    // slower clock. Include one more for rounded packet positions.
    ((11 * input.max(16_000)).div_ceil(16_000), period)
}

pub fn to_16k<T: ResampleSample>(samples: &[T], rate: u32) -> Vec<T> {
    resample_poly(samples, 16_000, rate as usize)
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
