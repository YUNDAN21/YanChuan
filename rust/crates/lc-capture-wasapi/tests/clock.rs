#![cfg(windows)]

use lc_capture::Clock;
use lc_capture_wasapi::PerformanceCounterClock;

#[test]
fn counter_is_monotonic_and_shares_time_base_across_threads() {
    let clock = PerformanceCounterClock::new().unwrap();
    let before = clock.now();
    let between = std::thread::spawn(|| {
        std::panic::catch_unwind(|| PerformanceCounterClock::new().unwrap().now())
    })
    .join()
    .unwrap()
    .unwrap();
    let after = clock.now();
    assert!(before.is_finite() && before > 0.0);
    assert!(before <= between && between <= after);
}
