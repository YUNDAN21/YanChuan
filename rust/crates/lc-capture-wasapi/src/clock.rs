use std::io;

use lc_capture::Clock;

// These Kernel32 functions require no additional windows crate features.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

/// Uses the same Windows time base as Python's `time.perf_counter`.
pub struct PerformanceCounterClock {
    ticks_per_second: i64,
}

impl PerformanceCounterClock {
    pub fn new() -> io::Result<Self> {
        let mut ticks_per_second = 0;
        // SAFETY: The pointer addresses a writable LARGE_INTEGER.
        if unsafe { QueryPerformanceFrequency(&mut ticks_per_second) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ticks_per_second })
    }
}

impl Clock for PerformanceCounterClock {
    fn now(&self) -> f64 {
        let mut ticks = 0;
        // SAFETY: The pointer addresses a writable LARGE_INTEGER. QPC succeeds
        // on supported Windows versions and is shared by all threads.
        unsafe { QueryPerformanceCounter(&mut ticks) };
        ticks as f64 / self.ticks_per_second as f64
    }
}
