//! Windows Core Audio devices and a shared performance-counter clock for `lc-capture`.

#[cfg(windows)]
mod clock;
#[cfg(windows)]
mod device;
#[cfg(windows)]
mod packet;
#[cfg(windows)]
mod stream;

#[cfg(windows)]
pub use clock::PerformanceCounterClock;
#[cfg(windows)]
pub use device::WasapiHost;
