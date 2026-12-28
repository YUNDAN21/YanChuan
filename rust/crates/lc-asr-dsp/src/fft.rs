use std::sync::Arc;

use rustfft::{Fft, FftPlanner, num_complex::Complex64};

/// A reusable forward FFT plan for a real-valued signal.
pub struct RealFft {
    plan: Arc<dyn Fft<f64>>,
}

impl RealFft {
    pub fn new(length: usize) -> Self {
        Self {
            plan: FftPlanner::new().plan_fft_forward(length),
        }
    }

    pub fn buffer(&self) -> RealFftBuffer<'_> {
        RealFftBuffer {
            plan: &*self.plan,
            spectrum: vec![Complex64::default(); self.plan.len()],
            scratch: vec![Complex64::default(); self.plan.get_inplace_scratch_len()],
        }
    }
}

pub struct RealFftBuffer<'a> {
    plan: &'a dyn Fft<f64>,
    spectrum: Vec<Complex64>,
    scratch: Vec<Complex64>,
}

impl RealFftBuffer<'_> {
    /// Transform one real frame and return the nonnegative frequencies, DC first.
    pub fn forward(&mut self, samples: impl ExactSizeIterator<Item = f64>) -> &[Complex64] {
        assert_eq!(samples.len(), self.spectrum.len());
        for (bin, sample) in self.spectrum.iter_mut().zip(samples) {
            *bin = Complex64::new(sample, 0.0);
        }
        self.plan
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        &self.spectrum[..self.plan.len() / 2 + 1]
    }
}
