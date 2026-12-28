//! Isolated Windows process for sherpa-onnx 2.0.4. Only the private pipes carry PCM and embeddings.
#[cfg(not(windows))]
fn main() {}
#[cfg(windows)]
fn main() {
    if windows::serve().is_err() {
        std::process::exit(1)
    }
}
#[cfg(windows)]
mod windows {
    use std::{
        ffi::{CString, c_char, c_void},
        io::{self, Read, Write},
        os::windows::ffi::OsStrExt,
        path::PathBuf,
    };
    type Ptr = *const c_void;
    type Str = *const c_char;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: Ptr, flags: u32) -> Ptr;
        fn GetProcAddress(lib: Ptr, name: Str) -> Ptr;
        fn SetErrorMode(mode: u32) -> u32;
    }
    #[repr(C)]
    struct Model {
        file: Str,
        threads: i32,
        debug: i32,
        provider: Str,
    }
    #[repr(C)]
    struct Pyannote {
        file: Str,
        shift: f32,
    }
    #[repr(C)]
    struct Segmentation {
        model: Pyannote,
        threads: i32,
        debug: i32,
        provider: Str,
    }
    #[repr(C)]
    struct Cluster {
        count: i32,
        threshold: f32,
        confidence: i32,
    }
    #[repr(C)]
    struct Config {
        segmentation: Segmentation,
        embedding: Model,
        cluster: Cluster,
        on: f32,
        off: f32,
    }
    #[repr(C)]
    struct Segment {
        start: f32,
        end: f32,
        speaker: i32,
        confidence: f32,
    }
    fn bad() -> io::Error {
        io::Error::other("invalid speaker model or pipe data")
    }
    // Progress packets precede the final segment count on the private pipe.
    // The callback can run on a native thread, so never hold stdout during inference.
    extern "C" fn progress(done: i32, total: i32) -> i32 {
        if total > 0 && (0..=total).contains(&done) {
            let mut packet = [0xff; 12];
            packet[4..8].copy_from_slice(&done.to_le_bytes());
            packet[8..].copy_from_slice(&total.to_le_bytes());
            let mut out = io::stdout().lock();
            if out.write_all(&packet).and_then(|_| out.flush()).is_err() {
                return 1;
            }
        }
        0
    }
    pub(super) fn serve() -> io::Result<()> {
        let mut lib: Vec<_> = std::env::current_exe()?
            .with_file_name("sherpa-onnx-c-api.dll")
            .as_os_str()
            .encode_wide()
            .collect();
        lib.push(0);
        let root = PathBuf::from(std::env::args_os().nth(1).ok_or_else(bad)?);
        if !root.is_absolute() {
            return Err(bad());
        }
        let file = |name: &str| {
            CString::new(root.join(name).to_str().ok_or_else(bad)?.as_bytes()).map_err(|_| bad())
        };
        let (cam, seg, eres) = (
            file("campplus.onnx")?,
            file("segmentation.onnx")?,
            file("eres2net.onnx")?,
        );
        let cpu = c"cpu".as_ptr();
        let model = |file| Model {
            file,
            threads: 2,
            debug: 0,
            provider: cpu,
        };
        let mut input = io::stdin().lock();
        let mut output = io::stdout();
        let report = std::env::args_os().nth(2).is_some_and(|arg| arg == "--progress");
        // SAFETY: the pinned C API uses the repr(C) layouts above. The DLL is resident
        // for the worker lifetime. Every result is copied before its matching destructor.
        unsafe {
            SetErrorMode(3);
            let handle = LoadLibraryExW(lib.as_ptr(), std::ptr::null(), 0x900);
            if handle.is_null() {
                return Err(bad());
            }
            macro_rules! call {($name:ident,$t:ty,$($v:expr),*)=>{{
 let p=GetProcAddress(handle,concat!("SherpaOnnx",stringify!($name),"\0").as_ptr().cast());
 if p.is_null(){return Err(bad())}
 std::mem::transmute::<Ptr,$t>(p)($($v),*)
 }}}
            let ex = call!(
                CreateSpeakerEmbeddingExtractor,
                unsafe extern "C" fn(&Model) -> Ptr,
                &model(cam.as_ptr())
            );
            if ex.is_null()
                || call!(
                    SpeakerEmbeddingExtractorDim,
                    unsafe extern "C" fn(Ptr) -> i32,
                    ex
                ) != 192
            {
                return Err(bad());
            }
            let mut header = [0u8; 4];
            while input.read_exact(&mut header).is_ok() {
                let size = u32::from_le_bytes(header);
                let n = (size & 0x7fffffff) as usize;
                if n < 400 || n > 345_600_000 {
                    return Err(bad());
                }
                let mut x = vec![0f32; n];
                input.read_exact(std::slice::from_raw_parts_mut(
                    x.as_mut_ptr().cast::<u8>(),
                    n * 4,
                ))?;
                if size >> 31 == 1 {
                    let cfg = Config {
                        segmentation: Segmentation {
                            model: Pyannote {
                                file: seg.as_ptr(),
                                shift: 0.5,
                            },
                            threads: 3,
                            debug: 0,
                            provider: cpu,
                        },
                        embedding: model(eres.as_ptr()),
                        cluster: Cluster {
                            count: -1,
                            threshold: 0.5,
                            confidence: 0,
                        },
                        on: 0.18,
                        off: 0.25,
                    };
                    let d = call!(
                        CreateOfflineSpeakerDiarization,
                        unsafe extern "C" fn(&Config) -> Ptr,
                        &cfg
                    );
                    if d.is_null() {
                        return Err(bad());
                    }
                    let r = if report {
                        call!(
                            OfflineSpeakerDiarizationProcessWithCallbackNoArg,
                            unsafe extern "C" fn(Ptr, *const f32, i32, extern "C" fn(i32, i32) -> i32) -> Ptr,
                            d,
                            x.as_ptr(),
                            n as i32,
                            progress
                        )
                    } else {
                        call!(
                            OfflineSpeakerDiarizationProcess,
                            unsafe extern "C" fn(Ptr, *const f32, i32) -> Ptr,
                            d,
                            x.as_ptr(),
                            n as i32
                        )
                    };
                    if r.is_null() {
                        return Err(bad());
                    }
                    let count = call!(
                        OfflineSpeakerDiarizationResultGetNumSegments,
                        unsafe extern "C" fn(Ptr) -> i32,
                        r
                    );
                    if !(0..=100000).contains(&count) {
                        return Err(bad());
                    }
                    output.write_all(&count.to_le_bytes())?;
                    if count > 0 {
                        let rows = call!(
                            OfflineSpeakerDiarizationResultSortByStartTime,
                            unsafe extern "C" fn(Ptr) -> *const Segment,
                            r
                        );
                        if rows.is_null() {
                            return Err(bad());
                        }
                        for s in std::slice::from_raw_parts(rows, count as usize) {
                            output.write_all(&s.start.to_le_bytes())?;
                            output.write_all(&s.end.to_le_bytes())?;
                        }
                        call!(
                            OfflineSpeakerDiarizationDestroySegment,
                            unsafe extern "C" fn(*const Segment) -> (),
                            rows
                        );
                    }
                    call!(
                        OfflineSpeakerDiarizationDestroyResult,
                        unsafe extern "C" fn(Ptr) -> (),
                        r
                    );
                    call!(
                        DestroyOfflineSpeakerDiarization,
                        unsafe extern "C" fn(Ptr) -> (),
                        d
                    );
                } else {
                    let s = call!(
                        SpeakerEmbeddingExtractorCreateStream,
                        unsafe extern "C" fn(Ptr) -> Ptr,
                        ex
                    );
                    if s.is_null() {
                        return Err(bad());
                    }
                    call!(
                        OnlineStreamAcceptWaveform,
                        unsafe extern "C" fn(Ptr, i32, *const f32, i32) -> (),
                        s,
                        16000,
                        x.as_ptr(),
                        n as i32
                    );
                    call!(
                        OnlineStreamInputFinished,
                        unsafe extern "C" fn(Ptr) -> (),
                        s
                    );
                    let mut v = [0u8; 768];
                    if call!(
                        SpeakerEmbeddingExtractorIsReady,
                        unsafe extern "C" fn(Ptr, Ptr) -> i32,
                        ex,
                        s
                    ) != 0
                    {
                        let p = call!(
                            SpeakerEmbeddingExtractorComputeEmbedding,
                            unsafe extern "C" fn(Ptr, Ptr) -> *const f32,
                            ex,
                            s
                        );
                        if !p.is_null() {
                            v.copy_from_slice(std::slice::from_raw_parts(p.cast::<u8>(), 768));
                            call!(
                                SpeakerEmbeddingExtractorDestroyEmbedding,
                                unsafe extern "C" fn(*const f32) -> (),
                                p
                            );
                        }
                    }
                    call!(DestroyOnlineStream, unsafe extern "C" fn(Ptr) -> (), s);
                    output.write_all(&v)?;
                }
                output.flush()?;
            }
            call!(
                DestroySpeakerEmbeddingExtractor,
                unsafe extern "C" fn(Ptr) -> (),
                ex
            );
        }
        Ok(())
    }
}
