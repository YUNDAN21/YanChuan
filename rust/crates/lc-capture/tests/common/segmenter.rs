use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lc_asr_core::{Result, Window, WindowSegmenter};

#[derive(Default)]
pub struct FakeSegmenter {
    pub closed: Arc<AtomicBool>,
}

impl WindowSegmenter for FakeSegmenter {
    fn start(&self) -> Option<f64> {
        None
    }
    fn feed(&mut self, _: &[f32], _: f64) -> Result<Vec<Window>> {
        Ok(Vec::new())
    }
    fn partial(&mut self, _: f64) -> Option<Window> {
        None
    }
    fn flush(&mut self, _: f64) -> Option<Window> {
        None
    }
    fn close(&mut self) -> Result<()> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }
}
