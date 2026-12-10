use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lc_asr_core::{AudioChunks, AudioSource, FileDecoder};
use lc_backend::verification::PacedFile;
use lc_capture::{Capture, CaptureState, Clock, RecordingReceiver};
use lc_service::runtime::verification_decoder;
use parking_lot::Mutex;

const RATE: u32 = 16_000;
const PATTERN: [i16; 4] = [8192, -32768, 16384, 1];

#[derive(Default)]
struct TestClock(AtomicU64);

impl TestClock {
    fn set(&self, time: f64) {
        self.0.store(time.to_bits(), Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn now(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

struct Wav(PathBuf);

impl Wav {
    fn create(rate: u32, frames: u32, sparse: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (path, mut file) = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("lc-paced-{}-{id}.wav", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (path, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create fixture: {error}"),
            }
        };
        write_header(&mut file, rate, frames);
        if sparse {
            file.set_len(56 + u64::from(frames) * 2).unwrap();
        } else {
            let bytes: Vec<_> = PATTERN
                .into_iter()
                .cycle()
                .take(frames as usize)
                .flat_map(i16::to_le_bytes)
                .collect();
            file.write_all(&bytes).unwrap();
        }
        Self(path)
    }
}

impl Drop for Wav {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).unwrap();
    }
}

fn write_header(file: &mut File, rate: u32, frames: u32) {
    // Include an odd-sized metadata chunk and its alignment byte.
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(48 + frames * 2).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt ").unwrap();
    file.write_all(&16_u32.to_le_bytes()).unwrap();
    file.write_all(&[1, 0, 1, 0]).unwrap();
    file.write_all(&rate.to_le_bytes()).unwrap();
    file.write_all(&(rate * 2).to_le_bytes()).unwrap();
    file.write_all(&[2, 0, 16, 0]).unwrap();
    file.write_all(b"JUNK\x03\x00\x00\x00tag\x00data").unwrap();
    file.write_all(&(frames * 2).to_le_bytes()).unwrap();
}

struct UnusedDecoder;

impl FileDecoder for UnusedDecoder {
    fn chunks<'a>(&'a self, _: AudioSource<'a>, _: f64) -> AudioChunks<'a> {
        panic!("16 kHz PCM16 should use direct disk reads")
    }
}

#[derive(Default)]
struct Recording(Mutex<Vec<u8>>);

impl RecordingReceiver for Recording {
    fn append_pcm(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().extend(bytes);
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn clock_controls_availability_and_stops_at_the_end_of_the_last_pass() {
    let frames = 3201;
    let file = Wav::create(RATE, frames, false);
    let source = Arc::new(
        PacedFile::open(
            &file.0,
            &UnusedDecoder,
            Some(2.0),
            NonZeroU64::new(3).unwrap(),
        )
        .unwrap(),
    );
    let clock = Arc::new(TestClock::default());
    let capture = source.capture(None, clock.clone());
    let seconds = |frames| f64::from(frames) / f64::from(RATE);

    clock.set(1.0);
    capture.start().unwrap();
    assert_eq!(capture.status().state, CaptureState::Recording);
    assert_eq!(capture.status().duration_seconds, 0.0);
    clock.set(1.0625);
    assert_eq!(capture.status().duration_seconds, 0.125);
    let available = capture.window(0.0, 0.2).unwrap();
    assert_eq!(available.samples().len(), 2000);
    assert_eq!(capture.status().state, CaptureState::Recording);

    let total = seconds(frames * 3);
    clock.set(1.0 + total / 2.0 - 1e-6);
    assert_eq!(capture.status().state, CaptureState::Recording);
    clock.set(1.0 + total / 2.0 + 1e-6);
    assert_eq!(capture.status().state, CaptureState::Stopped);
    assert_eq!(capture.status().duration_seconds, total);
    let seam = capture
        .window(seconds(frames - 2), seconds(frames + 3))
        .unwrap();
    let expected = [PATTERN[3], PATTERN[0], PATTERN[0], PATTERN[1], PATTERN[2]]
        .map(|sample| f32::from(sample) / 32768.0);
    assert_eq!(seam.samples(), expected);
    clock.set(4.0);
    assert_eq!(capture.status().duration_seconds, total);
}

#[test]
fn normal_stop_freezes_the_clock_and_records_each_frame_once() {
    let file = Wav::create(RATE, 3200, false);
    let source = Arc::new(
        PacedFile::open(
            &file.0,
            &UnusedDecoder,
            Some(1.0),
            NonZeroU64::new(2).unwrap(),
        )
        .unwrap(),
    );
    let clock = Arc::new(TestClock::default());
    let recording = Arc::new(Recording::default());
    let capture = source.capture(Some(recording.clone()), clock.clone());
    capture.start().unwrap();
    clock.set(0.125);
    capture.heartbeat();
    assert_eq!(recording.0.lock().len(), 4000);
    clock.set(0.25);
    capture.as_stoppable().unwrap().request_stop();
    clock.set(1.0);
    capture.stop().unwrap();
    capture.heartbeat();
    capture.stop().unwrap();
    assert_eq!(capture.status().duration_seconds, 0.25);
    assert_eq!(capture.status().state, CaptureState::Stopped);
    let expected: Vec<_> = PATTERN
        .into_iter()
        .cycle()
        .take(4000)
        .flat_map(i16::to_le_bytes)
        .collect();
    assert_eq!(*recording.0.lock(), expected);
}

#[test]
fn non_native_rate_uses_the_shared_decoder_and_replays_its_resampled_blocks() {
    let file = Wav::create(44_100, 44_103, false);
    let decoder = verification_decoder();
    let expected: Vec<f32> = decoder
        .chunks(AudioSource::Path(&file.0), 0.5)
        .flat_map(|result| result.unwrap().audio.into_samples())
        .collect();
    let source =
        Arc::new(PacedFile::open(&file.0, &decoder, None, NonZeroU64::new(2).unwrap()).unwrap());
    let capture = source.capture(None, Arc::new(TestClock::default()));
    capture.start().unwrap();
    assert_eq!(capture.status().state, CaptureState::Stopped);
    let repeat = capture
        .window(0.0, capture.status().duration_seconds)
        .unwrap();
    assert_eq!(
        repeat.samples(),
        [expected.as_slice(), expected.as_slice()].concat()
    );
}

struct MeasuredAllocator;

thread_local! {
    static ALLOCATIONS: Cell<Option<(isize, isize)>> = const { Cell::new(None) };
}

// SAFETY: All requests are forwarded to System with unchanged pointers and layouts.
unsafe impl GlobalAlloc for MeasuredAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies the valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            allocated(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        allocated(-(layout.size() as isize));
        // SAFETY: The caller supplies the original allocation and layout.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn allocated(bytes: isize) {
    let _ = ALLOCATIONS.try_with(|stats| {
        if let Some((live, peak)) = stats.get() {
            let live = live + bytes;
            stats.set(Some((live, peak.max(live))));
        }
    });
}

#[global_allocator]
static ALLOCATOR: MeasuredAllocator = MeasuredAllocator;

#[test]
fn capture_heap_peak_is_constant_for_larger_files_and_more_loops() {
    fn measure(frames: u32, loops: u64) -> isize {
        let file = Wav::create(RATE, frames, true);
        ALLOCATIONS.set(Some((0, 0)));
        {
            let source = Arc::new(
                PacedFile::open(
                    &file.0,
                    &UnusedDecoder,
                    None,
                    NonZeroU64::new(loops).unwrap(),
                )
                .unwrap(),
            );
            let capture = source.capture(None, Arc::new(TestClock::default()));
            capture.start().unwrap();
            let end = capture.status().duration_seconds;
            for start in [0.0, end - 1.0] {
                let audio = capture.window(start, start + 1.0).unwrap();
                assert_eq!(audio.samples().len(), RATE as usize);
            }
            capture.stop().unwrap();
        }
        let (_, peak) = ALLOCATIONS.replace(None).unwrap();
        peak
    }

    let short = measure(RATE * 2, 1);
    let long = measure(RATE * 90, 80); // two hours of virtual playback
    assert!(short > 0);
    assert_eq!(long, short);
    assert!(long < 16 * 1024 * 1024, "peak heap allocation: {long}");
}
