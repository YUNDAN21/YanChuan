use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
type Result<T> = std::result::Result<T, String>;
#[derive(Default)]
struct Session {
    file: Mutex<Option<PathBuf>>,
    busy: AtomicBool,
    cancel: AtomicBool,
}
fn root() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}
fn temp() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "YanChuan-Lab-{}-{}",
            std::process::id(),
            now.as_nanos()
        ))
    })
    .clone()
}
fn replace_audio(state: &Session, next: Option<PathBuf>) {
    let mut current = state.file.lock().unwrap();
    if *current == next {
        return;
    }
    if let Some(f) = std::mem::replace(&mut *current, next)
        && f.parent() == Some(temp().as_path())
        && f.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("decoded-"))
    {
        let _ = fs::remove_file(f);
    }
}
fn child(state: &Session, cmd: &mut Command) -> Result<Vec<u8>> {
    let mut p = cmd
        .creation_flags(0x08000000)
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "缺少运行组件，请检查工具目录和本机 FFmpeg。")?;
    let mut stdout = p.stdout.take().unwrap();
    let thread = std::thread::spawn(move || {
        let mut v = Vec::new();
        stdout.read_to_end(&mut v).map(|_| v)
    });
    loop {
        if state.cancel.load(Ordering::Acquire) {
            let _ = p.kill();
            let _ = p.wait();
            let _ = thread.join();
            return Err("已取消".into());
        }
        if let Some(status) = p.try_wait().map_err(|_| "读取进程状态失败")? {
            let data = thread
                .join()
                .map_err(|_| "读取失败")?
                .map_err(|_| "读取失败")?;
            return if status.success() {
                Ok(data)
            } else {
                Err("分析失败，请检查文件、模型和设备。".into())
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(40))
    }
}
fn prepare(state: &Session, path: &Path) -> Result<Value> {
    if !path.is_file() {
        return Err("文件不存在".into());
    }
    let mut f = File::open(path).map_err(|_| "录音无法读取")?;
    let mut header = [0u8; 44];
    let plain = f.read_exact(&mut header).is_ok()
        && &header[..4] == b"RIFF"
        && &header[8..16] == b"WAVEfmt "
        && header[20..28] == [1, 0, 1, 0, 128, 62, 0, 0]
        && header[34..36] == [16, 0]
        && &header[36..40] == b"data"
        && u32::from_le_bytes(header[40..44].try_into().unwrap()) as u64 + 44
            == f.metadata().map_err(|_| "读取失败")?.len();
    let audio = if plain {
        path.to_owned()
    } else {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let target = temp().join(format!(
            "decoded-{}.wav",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let ffmpeg = std::env::var_os("YANCHUAN_FFMPEG")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from("ffmpeg.exe"));
        let mut cmd = Command::new(ffmpeg);
        f.seek(SeekFrom::Start(0)).map_err(|_| "读取失败")?;
        cmd.args([
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "fd",
            "-i",
            "fd:",
            "-map",
            "0:a:0",
            "-vn",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            "-map_metadata",
            "-1",
            "-fflags",
            "+bitexact",
            "-n",
        ])
        .arg(&target);
        cmd.stdin(Stdio::from(f));
        if let Err(e) = child(state, &mut cmd) {
            let _ = fs::remove_file(&target);
            return Err(e);
        }
        target
    };
    let inspect = || -> Result<Value> {
        let mut input = File::open(&audio).map_err(|_| "读取失败")?;
        let size = input
            .metadata()
            .map_err(|_| "读取失败")?
            .len()
            .saturating_sub(44);
        if size < 3200 || size > 1_382_400_000 {
            return Err("请选择 0.1 秒至 12 小时内的录音。".into());
        }
        input.seek(SeekFrom::Start(44)).map_err(|_| "读取失败")?;
        let mut buf = vec![0; 2 * (size as usize / 2).div_ceil(4096)];
        let mut peaks = Vec::new();
        loop {
            if state.cancel.load(Ordering::Acquire) {
                return Err("已取消".into());
            }
            let n = input.read(&mut buf).map_err(|_| "读取失败")?;
            if n == 0 {
                break;
            }
            peaks.push(
                buf[..n]
                    .chunks_exact(2)
                    .map(|x| i16::from_le_bytes([x[0], x[1]]).unsigned_abs())
                    .max()
                    .unwrap_or_default(),
            );
        }
        Ok(
            json!({"name":path.file_name().unwrap().to_string_lossy(),"duration":size as f64/32000.,"peaks":peaks}),
        )
    };
    let info = inspect();
    if info.is_ok() {
        replace_audio(state, Some(audio));
    } else if !plain {
        let _ = fs::remove_file(audio);
    }
    info
}

#[test]
fn rejected_or_cancelled_pick_keeps_the_previous_audio() {
    let state = Session::default();
    let dir = temp();
    fs::create_dir_all(&dir).unwrap();
    let wav = |name: &str, size: u32| {
        let path = dir.join(name);
        let mut bytes = vec![0; 44 + size as usize];
        bytes[..4].copy_from_slice(b"RIFF");
        bytes[4..8].copy_from_slice(&(size + 36).to_le_bytes());
        bytes[8..16].copy_from_slice(b"WAVEfmt ");
        bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
        bytes[20..28].copy_from_slice(&[1, 0, 1, 0, 128, 62, 0, 0]);
        bytes[28..32].copy_from_slice(&32000u32.to_le_bytes());
        bytes[32..36].copy_from_slice(&[2, 0, 16, 0]);
        bytes[36..40].copy_from_slice(b"data");
        bytes[40..44].copy_from_slice(&size.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        path
    };
    let original = wav("original.wav", 3200);
    let short = wav("short.wav", 1600);
    let other = wav("other.wav", 6400);
    prepare(&state, &original).unwrap();
    assert!(prepare(&state, &short).is_err());
    assert_eq!(state.file.lock().unwrap().as_ref(), Some(&original));
    state.cancel.store(true, Ordering::Release);
    assert!(prepare(&state, &other).is_err());
    assert_eq!(state.file.lock().unwrap().as_ref(), Some(&original));
    for path in [original, short, other] {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[tauri::command]
async fn perform(window: WebviewWindow, kind: String) -> Result<Value> {
    let state = window.state::<Arc<Session>>().inner().clone();
    if state.busy.swap(true, Ordering::AcqRel) {
        return Err("已有任务正在运行".into());
    }
    state.cancel.store(false, Ordering::Release);
    let worker = state.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = &worker;
        if kind == "pick" {
            let Some(file) = window
                .dialog()
                .file()
                .set_parent(&window)
                .add_filter(
                    "录音和视频",
                    &[
                        "wav", "flac", "mp3", "m4a", "aac", "mp4", "webm", "ogg", "opus", "mkv",
                        "wma", "mov",
                    ],
                )
                .blocking_pick_file()
            else {
                return Ok(Value::Null);
            };
            return prepare(state, &file.into_path().map_err(|_| "请选择本地文件")?);
        }
        if matches!(kind.as_str(), "clean" | "overlap" | "noise8" | "fast25") {
            return prepare(state, &root().join("samples").join(format!("{kind}.wav")));
        }
        let file = state.file.lock().unwrap().clone().ok_or("请先选择录音")?;
        let mut cmd = match kind.as_str() {
            "D" => {
                let mut c = Command::new(root().join("node.exe"));
                c.arg(root().join("dedicated-run.cjs"));
                c
            }
            "A" | "B" | "C" | "text" => {
                let mut c = Command::new(root().join(if kind == "A" {
                    "baseline.exe"
                } else {
                    "analyze.exe"
                }));
                c.arg(&kind);
                c
            }
            _ => return Err("无效操作".into()),
        };
        cmd.current_dir(root()).arg(file);
        let output = child(state, &mut cmd)?;
        serde_json::from_slice(&output).map_err(|_| "分析器没有返回结果".into())
    })
    .await;
    state.busy.store(false, Ordering::Release);
    result.map_err(|_| "任务失败")?
}
#[tauri::command]
fn cancel(state: tauri::State<'_, Arc<Session>>) {
    state.cancel.store(true, Ordering::Release)
}
#[tauri::command]
fn clip(state: tauri::State<'_, Arc<Session>>, start: f64) -> Result<tauri::ipc::Response> {
    if !start.is_finite() || start < 0. {
        return Err("无效时间".into());
    }
    let mut f = File::open(state.file.lock().unwrap().as_ref().ok_or("尚未选择录音")?)
        .map_err(|_| "读取失败")?;
    f.seek(SeekFrom::Start(
        44 + (16000. * start.min(43200.)) as u64 * 2,
    ))
    .map_err(|_| "读取失败")?;
    let mut data = Vec::new();
    f.take(8 * 32000)
        .read_to_end(&mut data)
        .map_err(|_| "读取失败")?;
    Ok(tauri::ipc::Response::new(data))
}
fn verifying() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == "--verify-samples")
}

#[tauri::command]
fn verified(window: WebviewWindow, ok: bool) {
    if verifying() {
        window.app_handle().exit(if ok { 0 } else { 2 });
    }
}

pub fn run() {
    if fs::create_dir(temp()).is_err() {
        return;
    }
    let state = Arc::new(Session::default());
    let app = tauri::Builder::default()
        .manage(state.clone())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![perform, cancel, clip, verified])
        .setup(|app| {
            let verify = verifying();
            let profile = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(temp)
                .join("YanChuanLab")
                .join("WebView2");
            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .visible(!verify)
                    .data_directory(profile)
                    .title("言川 · 发言人识别实验室")
                    .inner_size(1200., 820.)
                    .min_inner_size(880., 650.)
                    .on_navigation(|url| {
                        matches!(
                            (url.scheme(), url.host_str()),
                            ("http" | "https", Some("tauri.localhost"))
                                | ("tauri", Some("localhost"))
                        )
                    })
                    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                    .initialization_script(if verify {
                        "window.__VERIFY_SAMPLES__ = true;"
                    } else {
                        ""
                    })
                    .build()?;
            let _ = window;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("desktop");
    app.run(move |_, event| {
        if let tauri::RunEvent::Exit = event {
            state.cancel.store(true, Ordering::Release);
            for _ in 0..50 {
                if !state.busy.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(40))
            }
            replace_audio(&state, None);
            // A previous decoder output may have been held open at switch time.
            if let Ok(files) = fs::read_dir(temp()) {
                for file in files.flatten() {
                    let name = file.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("decoded-") && name.ends_with(".wav") {
                        let _ = fs::remove_file(file.path());
                    }
                }
            }
            let _ = fs::remove_dir(temp());
        }
    });
}
