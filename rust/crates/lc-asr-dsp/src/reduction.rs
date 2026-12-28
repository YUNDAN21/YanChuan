use std::ops::Add;

#[inline]
fn pairwise_sum<T: Add<Output = T> + Copy>(
    length: usize,
    negative_zero: T,
    sample: impl Fn(usize) -> T + Copy,
    start: usize,
) -> T {
    if length < 8 {
        return (start..start + length).fold(negative_zero, |sum, index| sum + sample(index));
    }
    if length <= 128 {
        let mut lanes: [T; 8] = std::array::from_fn(|lane| sample(start + lane));
        let aligned = length - length % 8;
        for offset in (8..aligned).step_by(8) {
            for (lane, sum) in lanes.iter_mut().enumerate() {
                *sum = *sum + sample(start + offset + lane);
            }
        }
        let sum = ((lanes[0] + lanes[1]) + (lanes[2] + lanes[3]))
            + ((lanes[4] + lanes[5]) + (lanes[6] + lanes[7]));
        return (aligned..length).fold(sum, |sum, offset| sum + sample(start + offset));
    }
    let midpoint = length / 2;
    let midpoint = midpoint - midpoint % 8;
    pairwise_sum(midpoint, negative_zero, sample, start)
        + pairwise_sum(length - midpoint, negative_zero, sample, start + midpoint)
}

/// NumPy's add.reduce on contiguous f32 values, including its +0 identity.
pub fn sum_f32(samples: &[f32]) -> f32 {
    0.0 + pairwise_sum(samples.len(), -0.0, |index| samples[index], 0)
}

/// NumPy's add.reduce on contiguous f64 values.
pub fn sum_f64(samples: &[f64]) -> f64 {
    0.0 + pairwise_sum(samples.len(), -0.0, |index| samples[index], 0)
}

pub fn mean_f32(samples: &[f32]) -> f32 {
    (f64::from(sum_f32(samples)) / samples.len() as f64) as f32
}

/// Population variance, with both subtraction and squaring rounded to f32.
pub fn var_f32(samples: &[f32]) -> f32 {
    let mean = mean_f32(samples);
    let sum = 0.0
        + pairwise_sum(
            samples.len(),
            -0.0_f32,
            |index| {
                let difference = samples[index] - mean;
                difference * difference
            },
            0,
        );
    (f64::from(sum) / samples.len() as f64) as f32
}
